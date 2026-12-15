//! The charges to a project, as recorded in the detailed usage cost export of its billing account
//! to BigQuery.
//!
//! The project's file, `accounts/google-cloud/<project>.toml`, names the export's dataset:
//! `billing-export = "<project>.<dataset>"`. If the file names no dataset, no cost is read for the
//! project. A read is one query of the export's tables
//! `gcp_billing_export_resource_v1_<billing account>` for the current and the previous invoice
//! month, after credits, by service and currency; it stores nothing. The query runs as a job in
//! the dataset's project, on which the service account needs BigQuery Job User, and reads the
//! dataset, on which it needs BigQuery Data Viewer. It reads the usage partitions from the start
//! of the month before the previous one, so that usage reported late into either invoice month
//! is counted, and it is billed for at most [`BILLED`] bytes.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use http::Method;
use locket::schema::provider::cost::{Charge, Month};
use locket::schema::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::DeserializeFromStr;

use crate::client::Client;
use crate::wire::{QueryResults, Row};

/// BigQuery's API.
const BIGQUERY: &str = "https://bigquery.googleapis.com/bigquery/v2/";

/// The maximum number of bytes billed for one read's query: 1 GiB. BigQuery fails a query that
/// would exceed it.
const BILLED: &str = "1073741824";

/// How long one call waits for the query to finish, in milliseconds.
const WAIT: u32 = 30_000;

/// A project's file, `accounts/google-cloud/<project>.toml`: the dataset to which its billing
/// account exports its cost, and where the buckets of hosts' services are created.
///
/// ```toml
/// billing-export = "acme-infra.billing"
/// buckets = { location = "australia-southeast1", storage-class = "NEARLINE" }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct File {
    /// The dataset to which the billing account exports the project's cost.
    billing_export: Option<Dataset>,
    /// Where the project creates the buckets that hosts' services write, or `None` if it creates
    /// none.
    pub(crate) buckets: Option<Buckets>,
}

/// `buckets`: the location of the buckets of hosts' services, a region or multi-region, and
/// their default storage class, both as Cloud Storage names them. The storage class is
/// `STANDARD` if none is configured.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Buckets {
    /// The buckets' location.
    pub(crate) location: String,
    /// The buckets' default storage class.
    pub(crate) storage_class: Option<String>,
}

impl FromStr for File {
    type Err = Error;

    /// Parses a project's file.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] naming the part of the file that is malformed.
    fn from_str(text: &str) -> Result<File> {
        toml::from_str(text)
            .map_err(|error| Error::Reject(format!("invalid project file: {error}")))
    }
}

/// A BigQuery dataset: `<project>.<dataset>`.
#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr)]
pub(crate) struct Dataset {
    /// The project that contains the dataset, in which the query runs as a job.
    project: String,
    /// The dataset's name in the project.
    dataset: String,
}

impl FromStr for Dataset {
    type Err = Error;

    /// Parses `<project>.<dataset>`.
    fn from_str(text: &str) -> Result<Dataset> {
        match text.split_once('.') {
            Some((project, dataset))
                if !project.is_empty() && !dataset.is_empty() && !dataset.contains('.') =>
            {
                Ok(Dataset {
                    project: project.to_owned(),
                    dataset: dataset.to_owned(),
                })
            }
            _ => Err(Error::Reject(format!(
                "expected `<project>.<dataset>`, found `{text}`"
            ))),
        }
    }
}

impl fmt::Display for Dataset {
    /// Writes `<project>.<dataset>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.project, self.dataset)
    }
}

/// Returns the request body of the query for the cost of `project` in the export in `dataset`,
/// by invoice month, service and currency, after credits, for the current and the previous
/// invoice month. Cloud Billing counts invoice months in Pacific time.
fn query(dataset: &Dataset, project: &str) -> Value {
    let query = format!(
        "SELECT invoice.month, service.description, currency, \
         SUM(CAST(cost AS NUMERIC)) + SUM(IFNULL((SELECT SUM(CAST(credit.amount AS NUMERIC)) \
         FROM UNNEST(credits) AS credit), 0)) \
         FROM `{dataset}.gcp_billing_export_resource_v1_*` \
         WHERE _PARTITIONTIME >= TIMESTAMP(DATE_TRUNC(DATE_SUB(\
         CURRENT_DATE('America/Los_Angeles'), INTERVAL 2 MONTH), MONTH)) \
         AND invoice.month >= FORMAT_DATE('%Y%m', DATE_SUB(\
         CURRENT_DATE('America/Los_Angeles'), INTERVAL 1 MONTH)) \
         AND project.id = @project \
         GROUP BY 1, 2, 3"
    );
    json!({
        "query": query,
        "useLegacySql": false,
        "parameterMode": "NAMED",
        "queryParameters": [{
            "name": "project",
            "parameterType": { "type": "STRING" },
            "parameterValue": { "value": project },
        }],
        "maximumBytesBilled": BILLED,
        "timeoutMs": WAIT,
    })
}

/// Returns `text`, a decimal number, in millionths, rounded half away from zero. Returns `None`
/// if `text` is not a decimal number or is out of range.
fn micros(text: &str) -> Option<i64> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let decimal = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty()) || !decimal(whole) || !decimal(fraction) {
        return None;
    }
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let mut digits = fraction.bytes().map(|digit| i64::from(digit - b'0'));
    let mut part = 0;
    for _ in 0..6 {
        part = part * 10 + digits.next().unwrap_or(0);
    }
    if digits.next().is_some_and(|digit| digit >= 5) {
        part += 1;
    }
    let value = whole.checked_mul(1_000_000)?.checked_add(part)?;
    Some(if negative { -value } else { value })
}

/// Returns the monthly charges in `rows`, newest month first, with each month's charges sorted
/// highest first. Each row contains the invoice month as `YYYYMM`, the service, the currency and
/// the amount.
///
/// # Errors
///
/// [`Error::Reject`] for a row that does not have four cells, or whose amount is not a decimal
/// number.
fn months(rows: Vec<Row>) -> Result<Vec<Month>> {
    let mut months: BTreeMap<(String, String), Vec<Charge>> = BTreeMap::new();
    for row in rows {
        let invalid = |why: String| Error::Reject(format!("invalid cost row: {why}"));
        let cells = <[_; 4]>::try_from(row.f)
            .map_err(|cells| invalid(format!("{} cells, not 4", cells.len())))?;
        let [month, service, currency, amount] = cells.map(|cell| cell.v.unwrap_or_default());
        let micros = micros(&amount)
            .ok_or_else(|| invalid(format!("amount `{amount}` is no decimal number")))?;
        let month = match month.split_at_checked(4) {
            Some((year, month)) => format!("{year}-{month}"),
            None => month,
        };
        let charge = Charge { service, micros };
        months.entry((month, currency)).or_default().push(charge);
    }
    let months = months
        .into_iter()
        .rev()
        .map(|((month, currency), mut charges)| {
            charges.sort_by(|a, b| b.micros.cmp(&a.micros).then(a.service.cmp(&b.service)));
            Month {
                month,
                currency,
                charges,
            }
        });
    Ok(months.collect())
}

/// Returns the charges to `project` in its current and previous invoice months, as recorded in
/// the export named by its file `file`, read through `client`. Runs the query as a job in the
/// dataset's project, waits for it to finish, then reads the further pages of its results.
/// Returns `None` if the file names no export.
///
/// # Errors
///
/// [`Error::Reject`] if BigQuery rejects the query, and [`Error::Retry`] if BigQuery cannot
/// respond now.
pub(crate) async fn cost(
    client: &Client,
    project: &str,
    file: &File,
) -> Result<Option<Vec<Month>>> {
    let Some(dataset) = &file.billing_export else {
        return Ok(None);
    };
    let queries = format!("{BIGQUERY}projects/{}/queries", dataset.project);
    let answer: QueryResults = client
        .call(Method::POST, &queries, Some(&query(dataset, project)))
        .await?;
    let job = answer.job_reference.clone();
    let mut complete = answer.job_complete;
    let (mut rows, mut page) = if complete {
        (answer.rows, answer.page_token)
    } else {
        (Vec::new(), None)
    };
    while !complete || page.is_some() {
        let job = job
            .as_ref()
            .ok_or_else(|| Error::Reject("BigQuery returned no job for the query".into()))?;
        let mut url = url::Url::parse(&format!("{queries}/{}", job.job_id))
            .map_err(|_| Error::Reject(format!("invalid job `{}`", job.job_id)))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("timeoutMs", &WAIT.to_string());
            if let Some(location) = &job.location {
                query.append_pair("location", location);
            }
            if let Some(page) = &page {
                query.append_pair("pageToken", page);
            }
        }
        let results: QueryResults = client.call(Method::GET, url.as_str(), None).await?;
        complete = results.job_complete;
        if complete {
            rows.extend(results.rows);
            page = results.page_token.filter(|page| !page.is_empty());
        }
    }
    months(rows).map(Some)
}
