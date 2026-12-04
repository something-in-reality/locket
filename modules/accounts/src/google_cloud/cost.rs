//! The cost a project's billing account is charged, as its detailed usage cost export to
//! BigQuery holds it ([`Costs`]). The project's file names the export's dataset,
//! `billing-export = "<project>.<dataset>"`; a read is one query of the export's table
//! `gcp_billing_export_resource_v1_<billing account>`, of the current and the previous invoice
//! month, after credits, by service ([`Cost`]), and stores nothing.
//!
//! The query runs as a job of the dataset's project, which the service account needs BigQuery
//! Job User on, and reads the dataset, which it needs BigQuery Data Viewer on. It reads the
//! partitions of usage from the start of the month before the previous one, so usage reported
//! late into either invoice month is counted, and is billed for at most [`BILLED`] bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::error::Error;
use crate::google_cloud::{Dataset, Endpoints, Machine, Project};
use crate::locket::GOOGLE_CLOUD;
use google_cloud_auth::credentials::Credentials;
use google_cloud_bigquery_v2::client::JobService;
use google_cloud_bigquery_v2::model::{
    QueryParameter, QueryParameterType, QueryParameterValue, QueryRequest,
};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::Value as Json;

use super::called;
use crate::http::{Call, Cause, Failure, Refusal};

/// BigQuery's API.
pub(super) const BIGQUERY: &str = "https://bigquery.googleapis.com";

/// The most bytes one read's query is billed for: 1 GiB, past which BigQuery fails the query.
const BILLED: i64 = 1 << 30;

/// How long one call waits for the query to finish, in milliseconds.
const WAIT: u32 = 30_000;

/// What a project is charged in its billing account's current and previous invoice months,
/// newest first.
#[derive(Debug, Clone, PartialEq)]
pub struct Cost(Vec<Month>);

/// What a project is charged in one invoice month, in one currency.
#[derive(Debug, Clone, PartialEq)]
struct Month {
    /// The invoice month, `YYYY-MM`.
    month: String,
    /// The currency's code, as `AUD`.
    currency: String,
    /// The amount after credits.
    total: f64,
    /// Each service of a charge of a cent or more, with its amount after credits, highest
    /// first.
    services: Vec<(String, f64)>,
}

/// Returns `amount` as money: two decimals.
fn money(amount: f64) -> String {
    format!("{amount:.2}")
}

impl fmt::Display for Cost {
    /// Writes one line per invoice month: the month, the currency and the total aligned, then
    /// each service with its amount,
    /// `2026-12  AUD 12.35  Compute Engine 10.00, Cloud Storage 2.35`; with no month,
    /// `none this invoice month or the last`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return write!(f, "none this invoice month or the last");
        }
        let width = (self.0.iter())
            .map(|month| money(month.total).len())
            .max()
            .unwrap_or_default();
        for (index, month) in self.0.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            let Month {
                month,
                currency,
                total,
                services,
            } = month;
            write!(f, "{month}  {currency} {:>width$}", money(*total))?;
            let services: Vec<String> = (services.iter())
                .map(|(service, amount)| format!("{service} {}", money(*amount)))
                .collect();
            if !services.is_empty() {
                write!(f, "  {}", services.join(", "))?;
            }
        }
        Ok(())
    }
}

impl<'a> std::iter::Sum<&'a Cost> for Cost {
    /// Returns the total of `costs` in each invoice month and currency, by no service.
    fn sum<I: Iterator<Item = &'a Cost>>(costs: I) -> Cost {
        let mut totals: BTreeMap<(&str, &str), f64> = BTreeMap::new();
        for month in costs.flat_map(|cost| &cost.0) {
            *totals.entry((&month.month, &month.currency)).or_default() += month.total;
        }
        let months = totals
            .into_iter()
            .rev()
            .map(|((month, currency), total)| Month {
                month: month.to_owned(),
                currency: currency.to_owned(),
                total,
                services: Vec::new(),
            });
        Cost(months.collect())
    }
}

/// The cost of one service in one invoice month and currency, as the query answers it.
#[derive(Debug, Clone, PartialEq)]
struct Charge {
    /// The invoice month, `YYYYMM`.
    month: String,
    /// The service's name, as `Compute Engine`.
    service: String,
    /// The currency's code.
    currency: String,
    /// The amount after credits.
    amount: f64,
}

impl FromIterator<Charge> for Cost {
    /// Returns the cost of `charges`, by invoice month and currency, newest first.
    fn from_iter<I: IntoIterator<Item = Charge>>(charges: I) -> Cost {
        let mut months: BTreeMap<(String, String), Vec<(String, f64)>> = BTreeMap::new();
        for Charge {
            month,
            service,
            currency,
            amount,
        } in charges
        {
            months
                .entry((month, currency))
                .or_default()
                .push((service, amount));
        }
        let months = months
            .into_iter()
            .rev()
            .map(|((month, currency), mut services)| {
                let total = services.iter().map(|(_, amount)| amount).sum();
                services.sort_by(|(one, a), (two, b)| b.total_cmp(a).then(one.cmp(two)));
                services.retain(|(_, amount)| amount.abs() >= 0.005);
                let month = match month.split_at_checked(4) {
                    Some((year, month)) => format!("{year}-{month}"),
                    None => month,
                };
                Month {
                    month,
                    currency,
                    total,
                    services,
                }
            });
        Cost(months.collect())
    }
}

/// Returns the query of the cost of the project `@project` in `dataset`'s export, by invoice
/// month, service and currency, after credits, of the current and the previous invoice month,
/// which Cloud Billing counts in Pacific time.
fn query(dataset: &Dataset) -> String {
    format!(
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
    )
}

/// A row of a query's result: its cells in the order the query selects them.
#[derive(Debug, Deserialize)]
struct Row {
    f: Vec<Cell>,
}

/// A cell of a row: its value as text, `None` for null.
#[derive(Debug, Deserialize)]
struct Cell {
    v: Option<String>,
}

/// Returns the charge `row` holds: the month, service, currency and amount the query selects.
fn charge(row: serde_json::Map<String, Json>) -> Call<Charge> {
    let invalid = |why: String| Failure::Unknown(format!("invalid row of the cost query: {why}"));
    let row: Row =
        serde_json::from_value(Json::Object(row)).map_err(|error| invalid(error.to_string()))?;
    let [month, service, currency, amount] = <[Cell; 4]>::try_from(row.f)
        .map_err(|cells| invalid(format!("{} cells, not 4", cells.len())))?;
    let text = |cell: Cell| cell.v.unwrap_or_default();
    let amount = text(amount);
    Ok(Charge {
        month: text(month),
        service: text(service),
        currency: text(currency),
        amount: amount
            .parse()
            .map_err(|_| invalid(format!("amount `{amount}` is not a number")))?,
    })
}

/// Returns the cost of `project` in the export `dataset`, read with `credentials` from BigQuery
/// at `endpoint`: the query as a job of the dataset's project, then its results' further pages,
/// waiting for it to finish. The SDK's HTTP client takes rustls's process default provider
/// ([`http::provider`](crate::http::provider)).
async fn read(
    credentials: &Credentials,
    dataset: &Dataset,
    project: &str,
    endpoint: &str,
) -> Call<Cost> {
    crate::http::provider();
    let jobs = JobService::builder()
        .with_credentials(credentials.clone())
        .with_endpoint(endpoint)
        .build()
        .await
        .map_err(|error| {
            Failure::Refused(Refusal::Client {
                client: "JobService",
                source: Cause::new(error),
            })
        })?;
    let parameter = QueryParameter::new()
        .set_name("project")
        .set_parameter_type(QueryParameterType::new().set_type("STRING"))
        .set_parameter_value(QueryParameterValue::new().set_value(project));
    let request = QueryRequest::new()
        .set_query(query(dataset))
        .set_use_legacy_sql(false)
        .set_parameter_mode("NAMED")
        .set_query_parameters([parameter])
        .set_maximum_bytes_billed(BILLED)
        .set_timeout_ms(WAIT);
    let jobs_project = &dataset.project;
    let answer = jobs
        .query()
        .set_project_id(jobs_project)
        .set_query_request(request)
        .send()
        .await;
    let answer = called(answer)?;
    let job = answer.job_reference.unwrap_or_default();
    let location = job.location.unwrap_or_default();
    let mut complete = answer.job_complete.unwrap_or(false);
    let (mut rows, mut page) = match complete {
        true => (answer.rows, answer.page_token),
        false => (Vec::new(), String::new()),
    };
    while !complete || !page.is_empty() {
        let results = jobs
            .get_query_results()
            .set_project_id(jobs_project)
            .set_job_id(&job.job_id)
            .set_location(&location)
            .set_page_token(&page)
            .set_timeout_ms(WAIT)
            .send()
            .await;
        let results = called(results)?;
        complete = results.job_complete.unwrap_or(false);
        if complete {
            rows.extend(results.rows);
            page = results.page_token;
        }
    }
    rows.into_iter().map(charge).collect()
}

/// What each Google Cloud project the locket's machines run in, or whose file names its billing
/// export, is charged: its cost, why its read failed, or that it names no export.
///
/// Displayed, it is each project's heading, `google-cloud · <project>`, then its months indented,
/// or that it names no export with what names one; then, with several projects read, a `total`
/// heading with each month's total across them. A failed read is not displayed: it is one of
/// [`Costs::failures`].
#[derive(Debug, Clone)]
pub struct Costs(BTreeMap<String, Option<Call<Cost>>>);

impl Costs {
    /// Returns each project whose read failed, with why.
    pub fn failures(&self) -> impl Iterator<Item = (&str, &Failure)> {
        (self.0.iter()).filter_map(|(project, cost)| match cost {
            Some(Err(failure)) => Some((project.as_str(), failure)),
            _ => None,
        })
    }
}

impl fmt::Display for Costs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let indented = |f: &mut fmt::Formatter<'_>, lines: String| -> fmt::Result {
            lines.lines().try_for_each(|line| writeln!(f, "  {line}"))
        };
        let mut read = Vec::new();
        for (project, cost) in &self.0 {
            match cost {
                Some(Ok(cost)) => {
                    writeln!(f, "{GOOGLE_CLOUD} · {project}")?;
                    indented(f, cost.to_string())?;
                    read.push(cost);
                }
                Some(Err(_)) => {}
                None => {
                    writeln!(f, "{GOOGLE_CLOUD} · {project}")?;
                    writeln!(f, "  no billing export")?;
                    writeln!(
                        f,
                        "  help: name it as `billing-export = \"<project>.<dataset>\"` in \
                         `accounts/{GOOGLE_CLOUD}/{project}.toml`"
                    )?;
                }
            }
        }
        if read.len() > 1 {
            writeln!(f, "total")?;
            indented(f, read.into_iter().sum::<Cost>().to_string())?;
        }
        Ok(())
    }
}

/// Returns the cost of each project of `projects` a machine of `machines` runs in or whose file
/// names its billing export, each read with the token `key` against `endpoints`.
///
/// # Errors
///
/// [`Error::Table`] for a machine's table that breaks its grammar, [`Error::Project`] for a
/// machine in a project no file states, and [`Error::NoProject`] when there is no project to read.
pub(crate) async fn costs<'t>(
    machines: impl IntoIterator<Item = (&'t identity::Name, &'t provider::Table)>,
    projects: &BTreeMap<String, Project>,
    key: Call<SecretString>,
    endpoints: &Endpoints,
) -> Result<Costs, Error> {
    let mut used = BTreeSet::new();
    for (host, table) in machines {
        if table.kind != GOOGLE_CLOUD {
            continue;
        }
        let owner = format!("host `{host}`");
        let machine: Machine = (table.value.clone().try_into()).map_err(|source| Error::Table {
            owner: owner.clone(),
            source,
        })?;
        if !projects.contains_key(&machine.project) {
            return Err(Error::Project {
                owner,
                project: machine.project,
            });
        }
        used.insert(machine.project);
    }
    let exports: Vec<(&str, Option<&Dataset>)> = (projects.iter())
        .map(|(project, file)| (project.as_str(), file.billing_export.as_ref()))
        .filter(|(project, dataset)| dataset.is_some() || used.contains(*project))
        .collect();
    if exports.is_empty() {
        return Err(Error::NoProject);
    }
    let credentials = (exports.iter().any(|(_, dataset)| dataset.is_some()))
        .then(|| endpoints.credentials(key.as_ref()));
    let reads = exports.into_iter().map(|(project, dataset)| {
        let credentials = credentials.as_ref();
        async move {
            let cost = match (dataset, credentials) {
                (Some(dataset), Some(Ok(credentials))) => {
                    Some(read(credentials, dataset, project, &endpoints.bigquery).await)
                }
                (Some(_), Some(Err(failure))) => Some(Err(failure.clone())),
                (_, _) => None,
            };
            (project.to_owned(), cost)
        }
    });
    Ok(Costs(
        futures_util::future::join_all(reads)
            .await
            .into_iter()
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use google_cloud_auth::credentials::anonymous;
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::test_utils::answered;

    /// The export dataset of the tests.
    fn dataset() -> Dataset {
        "acme-infra.billing".parse().expect("a dataset")
    }

    /// Returns a row of the query's answer: the month, service, currency and amount.
    fn row(month: &str, service: &str, currency: &str, amount: &str) -> Json {
        json!({ "f": [{ "v": month }, { "v": service }, { "v": currency }, { "v": amount }] })
    }

    /// Returns the cost of the project `web` the export at `server` answers, read with no
    /// credentials.
    async fn cost_at(server: &MockServer) -> Call<Cost> {
        let credentials = anonymous::Builder::new().build();
        read(&credentials, &dataset(), "web", &server.uri()).await
    }

    // A read is one query of the export of one project, bounded in bytes billed and in standard
    // SQL, as a job of the dataset's project; a job that has not finished is waited on, and its
    // pages read. The cost is each invoice month newest first, its total aligned, and each
    // service of a charge of a cent or more, highest first; the total of several is each month's
    // alone. A refused query is the provider's answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_cost_is_each_invoice_month_by_service() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/bigquery/v2/projects/acme-infra/queries"))
            .and(body_partial_json(json!({
                "useLegacySql": false,
                "maximumBytesBilled": "1073741824",
                "parameterMode": "NAMED",
                "queryParameters": [{ "name": "project", "parameterType": { "type": "STRING" },
                                      "parameterValue": { "value": "web" } }],
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jobReference": { "projectId": "acme-infra", "jobId": "job_1", "location": "EU" },
                "jobComplete": false,
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bigquery/v2/projects/acme-infra/queries/job_1"))
            .and(wiremock::matchers::query_param("location", "EU"))
            .and(wiremock::matchers::query_param("pageToken", ""))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jobComplete": true,
                "rows": [
                    row("202611", "Compute Engine", "AUD", "130.1"),
                    row("202612", "Cloud Storage", "AUD", "2.35"),
                ],
                "pageToken": "2",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bigquery/v2/projects/acme-infra/queries/job_1"))
            .and(wiremock::matchers::query_param("pageToken", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jobComplete": true,
                "rows": [
                    row("202612", "Compute Engine", "AUD", "10"),
                    row("202612", "Networking", "AUD", "0.001"),
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;
        let cost = cost_at(&server).await.expect("the cost");
        expect![[r#"
            2026-12  AUD  12.35  Compute Engine 10.00, Cloud Storage 2.35
            2026-11  AUD 130.10  Compute Engine 130.10"#]]
        .assert_eq(&cost.to_string());
        expect!["none this invoice month or the last"].assert_eq(&Cost(Vec::new()).to_string());
        let doubled = [&cost, &cost].into_iter().sum::<Cost>();
        let totals: Vec<_> = (doubled.0.iter())
            .map(|month| {
                (
                    month.month.as_str(),
                    money(month.total),
                    month.services.len(),
                )
            })
            .collect();
        assert_eq!(
            totals,
            [
                ("2026-12", String::from("24.70"), 0),
                ("2026-11", String::from("260.20"), 0)
            ]
        );

        let refused = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/bigquery/v2/projects/acme-infra/queries"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "error": { "code": 403, "status": "PERMISSION_DENIED",
                           "message": "Access Denied: Project acme-infra: User does not have bigquery.jobs.create permission in project acme-infra." },
            })))
            .mount(&refused)
            .await;
        let failure = cost_at(&refused).await.expect_err("a refusal");
        assert!(matches!(failure, Failure::Refused(_)), "{failure:?}");
    }

    // Each project a machine runs in or whose file names its billing export is read: one that
    // names its export with the token, which a token that fails fails; one that names none is not
    // read, and says so with the help that names one. A machine in a project no file states, and
    // no project to read, are refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn costs_read_each_used_project_and_each_that_names_an_export() {
        let project = |text: &str| toml::from_str::<Project>(text).expect("a project");
        let projects = BTreeMap::from([
            (
                String::from("billed"),
                project("number = 1\nbilling-export = \"billed.billing\""),
            ),
            (String::from("plain"), project("number = 2")),
            (String::from("unused"), project("number = 3")),
        ]);
        let web = crate::test_utils::name("web");
        let machine = |project: &str| {
            crate::test_utils::table(
                GOOGLE_CLOUD,
                &format!(
                    "project = \"{project}\"\nzone = \"us-central1-a\"\n\
                     machine-type = \"c4a-standard-4\"\ndisk = \"100GiB\""
                ),
            )
        };
        let unread = || Err(answered("unread"));
        let endpoints = Endpoints::default();
        let plain = machine("plain");
        let read = costs([(&web, &plain)], &projects, unread(), &endpoints)
            .await
            .expect("the costs");
        assert!(matches!(
            read.failures().collect::<Vec<_>>()[..],
            [("billed", Failure::Refused(_))]
        ));
        expect![[r#"
            google-cloud · plain
              no billing export
              help: name it as `billing-export = "<project>.<dataset>"` in `accounts/google-cloud/plain.toml`
        "#]]
        .assert_eq(&read.to_string());

        let elsewhere = machine("elsewhere");
        let refused = costs([(&web, &elsewhere)], &projects, unread(), &endpoints).await;
        assert!(matches!(refused, Err(Error::Project { .. })), "{refused:?}");
        let none = costs([], &BTreeMap::new(), unread(), &endpoints).await;
        assert!(matches!(none, Err(Error::NoProject)), "{none:?}");
    }
}
