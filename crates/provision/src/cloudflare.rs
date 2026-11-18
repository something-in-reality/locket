//! `cloudflare`: the DNS records of the zones an account declares.
//!
//! An account is `providers/cloudflare/<account>.toml`, which names its zones, and its token is
//! an API token with Zone Read and DNS Write on them. A zone is found by its name; belmont creates
//! and deletes no zone.

use std::collections::BTreeMap;
use std::fmt;

use reqwest::Method;
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::Mark;
use crate::http::{self, Call, Failure};
use crate::plan::{Fields, Listed};
use crate::record::Kind as ResourceKind;

/// Cloudflare's API.
const API: &str = "https://api.cloudflare.com/client/v4/";

/// The field a record holds its content in.
pub(crate) const CONTENT: &str = "content";

/// A Cloudflare resource, with the name the zone tells it from its siblings by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Kind {
    /// A DNS record of a zone, by its type and name.
    DnsRecord {
        /// The zone's name.
        zone: String,
        /// The record's type, as `A`.
        r#type: String,
        /// The record's name, lower case, without a trailing dot.
        name: String,
    },
}

impl fmt::Display for Kind {
    /// Writes `dns_record/<zone>/<type>/<name>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::DnsRecord { zone, r#type, name } => {
                write!(f, "dns_record/{zone}/{type}/{name}", type = r#type)
            }
        }
    }
}

/// `providers/cloudflare/<account>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    /// The zones, by name.
    pub(crate) zones: BTreeMap<String, Zone>,
}

/// `[zones."<zone>"]`: a zone the account's records are in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Zone {}

/// A Cloudflare answer: its result, or its errors.
#[derive(Debug, Deserialize)]
struct Answer<T> {
    result: T,
    result_info: Option<ResultInfo>,
}

/// A list's paging.
#[derive(Debug, Deserialize)]
struct ResultInfo {
    total_pages: Option<u32>,
}

/// A zone, as far as its id.
#[derive(Debug, Deserialize)]
struct CloudflareZone {
    id: String,
}

/// A DNS record, as Cloudflare holds it.
#[derive(Debug, Deserialize)]
struct Record {
    id: String,
    r#type: String,
    name: String,
    content: String,
    comment: Option<String>,
}

/// One account's client: its token and its zones, and the cluster's mark.
#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    token: SecretString,
    zones: Vec<String>,
    mark: Mark,
    api: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("zones", &self.zones)
            .finish_non_exhaustive()
    }
}

/// Returns a name as records are compared: lower case, without a trailing dot.
fn normal(name: &str) -> String {
    name.trim_end_matches('.').to_lowercase()
}

/// Returns the message of a Cloudflare error body: each error's `<code>: <message>`.
fn message(body: &[u8]) -> Option<String> {
    let body: Json = serde_json::from_slice(body).ok()?;
    let errors: Vec<String> = body["errors"]
        .as_array()?
        .iter()
        .map(|error| {
            format!(
                "{}: {}",
                error["code"],
                error["message"].as_str().unwrap_or("")
            )
        })
        .collect();
    Some(errors.join("; "))
}

impl Client {
    /// Returns the client of `account` with `token`, marking what it creates with `mark`.
    pub(crate) fn new(account: &Account, token: SecretString, mark: Mark) -> Client {
        Client::at(account, token, mark, API)
    }

    /// Returns the client of `account` against the API at `api`.
    pub(crate) fn at(account: &Account, token: SecretString, mark: Mark, api: &str) -> Client {
        Client {
            http: http::client(),
            token,
            zones: account.zones.keys().cloned().collect(),
            mark,
            api: api.to_owned(),
        }
    }

    /// Sends `method` to `path` with `body` and reads the answer's result as `T`, with the
    /// answer's number of pages.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Json>,
    ) -> Call<(T, u32)> {
        let mut authorization = reqwest::header::HeaderValue::try_from(format!(
            "Bearer {}",
            self.token.expose_secret()
        ))
        .map_err(|_| Failure::Refused(String::from("the token is no header value")))?;
        authorization.set_sensitive(true);
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.api))
            .query(query)
            .header(reqwest::header::AUTHORIZATION, authorization);
        if let Some(body) = body {
            request = request.json(body);
        }
        let answer: Answer<T> = http::read(request.send().await, message).await?;
        let pages = answer
            .result_info
            .and_then(|info| info.total_pages)
            .unwrap_or(1);
        Ok((answer.result, pages))
    }

    /// Returns the id of the zone `zone`.
    async fn zone(&self, zone: &str) -> Call<String> {
        let (zones, _): (Vec<CloudflareZone>, _) = self
            .call(Method::GET, "zones", &[("name", zone.to_owned())], None)
            .await?;
        zones
            .into_iter()
            .next()
            .map(|zone| zone.id)
            .ok_or_else(|| Failure::Refused(format!("the token reaches no zone `{zone}`")))
    }

    /// Lists the `A` records of each of the account's zones.
    pub(crate) async fn read(&self) -> Call<Vec<Listed>> {
        let mut listed = Vec::new();
        for zone in &self.zones {
            let id = self.zone(zone).await?;
            let path = format!("zones/{id}/dns_records");
            let mut page = 1;
            loop {
                let query = [
                    ("type", String::from("A")),
                    ("per_page", String::from("100")),
                    ("page", page.to_string()),
                ];
                let (records, pages): (Vec<Record>, _) =
                    self.call(Method::GET, &path, &query, None).await?;
                listed.extend(records.into_iter().map(|record| Listed {
                    kind: ResourceKind::Cloudflare(Kind::DnsRecord {
                        zone: zone.clone(),
                        r#type: record.r#type,
                        name: normal(&record.name),
                    }),
                    id: record.id,
                    fields: Fields::from([(CONTENT, record.content)]),
                    marked: record.comment.as_deref() == Some(self.mark.to_string().as_str()),
                }));
                if page >= pages {
                    break;
                }
                page += 1;
            }
        }
        Ok(listed)
    }

    /// Creates the record `r#type` `name` in `zone` with `content`, unproxied, and returns its id.
    pub(crate) async fn create(
        &self,
        zone: &str,
        r#type: &str,
        name: &str,
        content: &str,
    ) -> Call<String> {
        let id = self.zone(zone).await?;
        let body = json!({
            "type": r#type,
            "name": name,
            "content": content,
            "ttl": 1,
            "proxied": false,
            "comment": self.mark.to_string(),
        });
        let (record, _): (Record, _) = self
            .call(
                Method::POST,
                &format!("zones/{id}/dns_records"),
                &[],
                Some(&body),
            )
            .await?;
        Ok(record.id)
    }

    /// Sets the content of the record `record` in `zone`.
    pub(crate) async fn update(&self, zone: &str, record: &str, content: &str) -> Call<String> {
        let id = self.zone(zone).await?;
        let path = format!("zones/{id}/dns_records/{record}");
        let (record, _): (Record, _) = self
            .call(
                Method::PATCH,
                &path,
                &[],
                Some(&json!({ "content": content })),
            )
            .await?;
        Ok(record.id)
    }

    /// Returns whether `zone` holds the record `record`, read by its id.
    pub(crate) async fn get(&self, zone: &str, record: &str) -> Call<bool> {
        let id = self.zone(zone).await?;
        let path = format!("zones/{id}/dns_records/{record}");
        match self.call::<Json>(Method::GET, &path, &[], None).await {
            Ok(_) => Ok(true),
            Err(Failure::Refused(message)) if message.starts_with("404") => Ok(false),
            Err(failure) => Err(failure),
        }
    }

    /// Deletes the record `record` in `zone`.
    pub(crate) async fn delete(&self, zone: &str, record: &str) -> Call<String> {
        let id = self.zone(zone).await?;
        let path = format!("zones/{id}/dns_records/{record}");
        let (_, _): (Json, _) = self.call(Method::DELETE, &path, &[], None).await?;
        Ok(record.to_owned())
    }
}
