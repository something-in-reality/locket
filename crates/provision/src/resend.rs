//! `resend`: the sending domains an account declares, each verified.
//!
//! An account is `providers/resend/<account>.toml`, and its token is an API key with full
//! access. A domain's region is fixed at its creation, so a change of it replaces the domain. A
//! domain is held to `verified`: one that is not is asked to verify against the DNS records
//! Resend names for it. Resend holds no free field for the cluster's id on a domain.
//!
//! ```toml
//! [domains."012.dev"]
//! region = "ap-northeast-1"
//! ```

use std::collections::BTreeMap;
use std::fmt;

use reqwest::Method;
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::api::Api;
use crate::http::{self, Call, Failure};
use crate::plan::{Fields, Listed};
use crate::record::Kind as ResourceKind;

/// Resend's API.
const API: &str = "https://api.resend.com/";

/// The field a domain holds its region in.
const REGION: &str = "region";

/// The field a domain holds its verification in.
const STATUS: &str = "status";

/// The status of a verified domain.
const VERIFIED: &str = "verified";

/// A Resend resource, by its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Kind {
    /// A sending domain.
    Domain {
        /// The domain's name.
        name: String,
    },
}

impl Kind {
    /// Returns the kind's name: `domain`.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Kind::Domain { .. } => "domain",
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `domain/<name>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Domain { name } => write!(f, "domain/{name}"),
        }
    }
}

/// Returns whether a change of `field` of a resource of `kind` needs a new resource: a domain's
/// region.
pub(crate) fn replaces(kind: &Kind, field: &str) -> bool {
    matches!(kind, Kind::Domain { .. }) && field == REGION
}

/// `providers/resend/<account>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    /// The domains, by name.
    #[serde(default)]
    pub(crate) domains: BTreeMap<String, Domain>,
}

/// `[domains."<domain>"]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Domain {
    /// Where Resend sends the domain's mail from.
    region: Region,
}

/// A region Resend sends from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
pub(crate) enum Region {
    /// North Virginia.
    #[serde(rename = "us-east-1")]
    #[strum(serialize = "us-east-1")]
    UsEast1,
    /// Ireland.
    #[serde(rename = "eu-west-1")]
    #[strum(serialize = "eu-west-1")]
    EuWest1,
    /// São Paulo.
    #[serde(rename = "sa-east-1")]
    #[strum(serialize = "sa-east-1")]
    SaEast1,
    /// Tokyo.
    #[serde(rename = "ap-northeast-1")]
    #[strum(serialize = "ap-northeast-1")]
    ApNortheast1,
}

impl Account {
    /// Returns the resources the account declares, each with its declared fields: its region,
    /// and that it is verified.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        self.domains
            .iter()
            .map(|(name, domain)| {
                let fields = Fields::from([
                    (String::from(REGION), Json::from(domain.region.to_string())),
                    (String::from(STATUS), Json::from(VERIFIED)),
                ]);
                (Kind::Domain { name: name.clone() }, fields)
            })
            .collect()
    }
}

/// A list, as Resend answers one.
#[derive(Debug, Deserialize)]
struct List<T> {
    data: Vec<T>,
}

/// A domain, as Resend holds it.
#[derive(Debug, Deserialize)]
struct ResendDomain {
    id: String,
    name: String,
    status: String,
    region: String,
}

/// One account's client: its token.
#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    token: SecretString,
    api: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

/// Returns the message of a Resend error body.
fn message(body: &[u8]) -> Option<String> {
    let body: Json = serde_json::from_slice(body).ok()?;
    body["message"].as_str().map(str::to_owned)
}

impl Client {
    /// Returns the client with `token`.
    pub(crate) fn new(token: SecretString) -> Client {
        Client::at(token, API)
    }

    /// Returns the client against the API at `api`.
    pub(crate) fn at(token: SecretString, api: &str) -> Client {
        Client {
            http: http::client(),
            token,
            api: api.to_owned(),
        }
    }

    /// Sends `method` to `path` with `body`, and reads the answer as `T`.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Json>,
    ) -> Call<T> {
        let mut authorization = reqwest::header::HeaderValue::try_from(format!(
            "Bearer {}",
            self.token.expose_secret()
        ))
        .map_err(|_| Failure::Refused(String::from("the token is no header value")))?;
        authorization.set_sensitive(true);
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.api))
            .header(reqwest::header::AUTHORIZATION, authorization);
        if let Some(body) = body {
            request = request.json(body);
        }
        http::read(request.send().await, message).await
    }
}

impl Api for Client {
    type Kind = Kind;

    /// Lists the account's domains.
    async fn read(&self, _: &[&Kind]) -> Call<Vec<Listed>> {
        let domains: List<ResendDomain> = self.call(Method::GET, "domains", None).await?;
        Ok(domains
            .data
            .into_iter()
            .map(|domain| Listed {
                kind: ResourceKind::Resend(Kind::Domain { name: domain.name }),
                id: domain.id,
                fields: Fields::from([
                    (String::from(REGION), Json::from(domain.region)),
                    (String::from(STATUS), Json::from(domain.status)),
                ]),
                marked: false,
            })
            .collect())
    }

    /// Creates the domain `kind` in its declared region and returns its id. Resend verifies it
    /// once asked, after its records stand.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<String> {
        let Kind::Domain { name } = kind;
        let region = fields.get(REGION).cloned().unwrap_or_default();
        let body = json!({ "name": name, "region": region });
        let created: ResendDomain = self.call(Method::POST, "domains", Some(&body)).await?;
        Ok(created.id)
    }

    /// Asks Resend to verify the domain held as `id`, the one field an update sets, and returns
    /// its id.
    async fn update(&self, _: &Kind, id: &str, fields: &Fields<Json>) -> Call<String> {
        if fields.keys().any(|field| field != STATUS) {
            return Err(Failure::Refused(String::from(
                "Resend changes no field of a domain but its verification",
            )));
        }
        let _: Json = self
            .call(Method::POST, &format!("domains/{id}/verify"), None)
            .await?;
        Ok(id.to_owned())
    }

    /// Deletes the domain held as `id`.
    async fn delete(&self, _: &Kind, id: &str) -> Call<String> {
        let _: Json = self
            .call(Method::DELETE, &format!("domains/{id}"), None)
            .await?;
        Ok(id.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::Account;

    #[test]
    fn a_domain_is_held_to_its_region_and_verified() {
        let account: Account = toml::from_str("[domains.\"012.dev\"]\nregion = \"ap-northeast-1\"")
            .expect("an account");
        let lines: Vec<String> = account
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [r#"domain/012.dev {"region":"ap-northeast-1","status":"verified"}"#]
        );
        assert!(toml::from_str::<Account>("[domains.\"012.dev\"]\nregion = \"mars-1\"").is_err());
        assert!(toml::from_str::<Account>("[keys.server]\ndomain = \"012.dev\"").is_err());
    }
}
