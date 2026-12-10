//! What a project was charged, as its billing account's detailed usage cost export to BigQuery
//! holds it.
//!
//! The project's file, `accounts/google-cloud/<project>.toml`, names the export's dataset:
//! `billing-export = "<project>.<dataset>"`; a project whose file names none has no cost read. A
//! read is one query of the export's tables
//! `gcp_billing_export_resource_v1_<billing account>`, of the current and the previous invoice
//! month, after credits, by service and currency, and stores nothing. The query runs as a job of
//! the dataset's project, which the service account needs BigQuery Job User on, and reads the
//! dataset, which it needs BigQuery Data Viewer on. It reads the partitions of usage from the
//! start of the month before the previous one, so usage reported late into either invoice month
//! is counted, and is billed for at most [`BILLED`] bytes.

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

/// The most bytes one read's query is billed for: 1 GiB, past which BigQuery fails the query.
const BILLED: &str = "1073741824";

/// How long one call waits for the query to finish, in milliseconds.
const WAIT: u32 = 30_000;

/// A project's file, `accounts/google-cloud/<project>.toml`: the dataset its billing account
/// exports its cost to, and where the buckets of hosts' services are made.
///
/// ```toml
/// billing-export = "acme-infra.billing"
/// buckets = { location = "australia-southeast1", storage-class = "NEARLINE" }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct File {
    /// The dataset its billing account exports its cost to.
    billing_export: Option<Dataset>,
    /// Where the project makes the buckets hosts' services write; none where it makes none.
    pub(crate) buckets: Option<Buckets>,
}

/// `buckets`: the location of the buckets of hosts' services, a region or multi-region, and
/// their default storage class, each in Cloud Storage's names; `STANDARD` where none is stated.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Buckets {
    /// Their location.
    pub(crate) location: String,
    /// Their default storage class.
    pub(crate) storage_class: Option<String>,
}

impl FromStr for File {
    type Err = Error;

    /// Parses a project's file.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] naming what the grammar refuses.
    fn from_str(text: &str) -> Result<File> {
        toml::from_str(text)
            .map_err(|error| Error::Reject(format!("invalid project file: {error}")))
    }
}

/// A BigQuery dataset: `<project>.<dataset>`.
#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr)]
pub(crate) struct Dataset {
    /// The project that holds it, which the query runs as a job of.
    project: String,
    /// Its name in the project.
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

/// Returns the body of the query of the cost of `project` in `dataset`'s export, by invoice month,
/// service and currency, after credits, of the current and the previous invoice month, which
/// Cloud Billing counts in Pacific time.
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

/// Returns `text`, a decimal number, in millionths, rounded half away from zero; `None` where it
/// is no decimal number or out of range.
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

/// Returns the months `rows` charge, each row the invoice month as `YYYYMM`, the service, the
/// currency and the amount: newest first, each month's charges the highest first.
///
/// # Errors
///
/// [`Error::Reject`] for a row that is not four cells, or whose amount is no decimal number.
fn months(rows: Vec<Row>) -> Result<Vec<Month>> {
    let mut months: BTreeMap<(String, String), Vec<Charge>> = BTreeMap::new();
    for row in rows {
        let invalid = |why: String| Error::Reject(format!("invalid row of the cost: {why}"));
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

/// Returns what `project` was charged in its current and previous invoice months, as the export
/// its file `file` names holds it, read through `client`: the query as a job of the dataset's
/// project, then its results' further pages, waiting for it to finish. Returns `None` where the
/// file names no export.
///
/// # Errors
///
/// [`Error::Reject`] where BigQuery refuses the query, and [`Error::Retry`] where it cannot
/// answer now.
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
            .ok_or_else(|| Error::Reject("BigQuery answered a query with no job".into()))?;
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

#[cfg(test)]
mod tests {
    use crate::wire::Cell;

    use super::*;

    fn row(month: &str, service: &str, currency: &str, amount: &str) -> Row {
        let cell = |value: &str| Cell {
            v: Some(value.to_owned()),
        };
        Row {
            f: vec![cell(month), cell(service), cell(currency), cell(amount)],
        }
    }

    #[test]
    fn an_amount_is_read_in_millionths() {
        assert_eq!(micros("130.1"), Some(130_100_000));
        assert_eq!(micros("-0.0000005"), Some(-1));
        assert_eq!(micros("2.35"), Some(2_350_000));
        assert_eq!(micros(".5"), Some(500_000));
        assert_eq!(micros("12"), Some(12_000_000));
        for refused in ["", "-", "1.2E-5", "a", "1.2.3"] {
            assert_eq!(micros(refused), None, "{refused}");
        }
    }

    // The cost is each invoice month newest first, each month's charges the highest first.
    #[test]
    fn the_cost_is_each_invoice_month_by_service() {
        let rows = vec![
            row("202611", "Compute Engine", "AUD", "130.1"),
            row("202612", "Cloud Storage", "AUD", "2.35"),
            row("202612", "Compute Engine", "AUD", "10"),
        ];
        let charge = |service: &str, micros: i64| Charge {
            service: service.into(),
            micros,
        };
        assert_eq!(
            months(rows),
            Ok(vec![
                Month {
                    month: "2026-12".into(),
                    currency: "AUD".into(),
                    charges: vec![
                        charge("Compute Engine", 10_000_000),
                        charge("Cloud Storage", 2_350_000)
                    ],
                },
                Month {
                    month: "2026-11".into(),
                    currency: "AUD".into(),
                    charges: vec![charge("Compute Engine", 130_100_000)],
                },
            ])
        );
        let short = Row { f: Vec::new() };
        assert!(matches!(months(vec![short]), Err(Error::Reject(_))));
    }

    #[test]
    fn a_project_s_file_names_its_billing_export() {
        let file: File = "billing-export = \"acme-infra.billing\""
            .parse()
            .expect("a project's file");
        let dataset = file.billing_export.expect("an export");
        assert_eq!(
            dataset,
            Dataset {
                project: "acme-infra".into(),
                dataset: "billing".into()
            }
        );
        assert_eq!("".parse::<File>(), Ok(File::default()));
        let file: File = "buckets = { location = \"eu\" }"
            .parse()
            .expect("a project's file");
        assert_eq!(
            file.buckets.map(|buckets| buckets.location),
            Some("eu".into())
        );
        for refused in ["billing-export = \"billing\"", "number = 1"] {
            assert!(
                matches!(refused.parse::<File>(), Err(Error::Reject(_))),
                "{refused}"
            );
        }
    }
}
