//! `cloudflare`: the DNS records, settings and bot management of a zone, and the R2 buckets of
//! the Cloudflare account.
//!
//! An account is a zone, `accounts/cloudflare/<zone>.toml`, or the Cloudflare account itself,
//! `accounts/cloudflare/<account-id>.toml`, named by its 32-digit hexadecimal id, which holds its
//! R2 buckets ([`r2`]). A zone's file holds the zone's settings and bot management alone, and
//! refuses `[[records]]`. The provider's token, `accounts/cloudflare/token.secret`, is an API
//! token with Zone Read and DNS Write on every zone, Zone Settings Write and Bot Management Write
//! on a zone that declares either, and Workers R2 Storage Write on an account that declares a
//! bucket. A zone is found by its name, in Punycode where it has Unicode labels; locket creates
//! and deletes no zone.
//!
//! ```toml
//! # accounts/cloudflare/012.dev.toml
//! settings = { ssl = "strict", always_use_https = "on" }
//! bot-management = { fight_mode = false, ai_training = "block" }
//! ```
//!
//! A zone's records are stated by what uses each name: a host's `locket.dns` and `locket.names`,
//! the `locket.dns` of the locket's own modules, and each domain a Resend account lists
//! ([`kinds`]). Each is marked as its locket's by its comment, `locket <id> <host>` of a host's
//! and `locket <id>` of the locket's own and Resend's ([`mark`](crate::mark)). A zone's client
//! reads the records no comment marks and those its own locket marks, with their comment, and
//! leaves those another locket marks unlisted, so each locket of a chain holds a zone to its own
//! statements; a record nothing states is deleted.
//!
//! A record is keyed by its type and name where one record of its type is stated at its name,
//! and a CNAME always: a changed content is an update of the held record. Otherwise it is keyed
//! by its type, name and content.
//!
//! A held record's name is read in full, lower case, without a trailing dot, its Unicode labels
//! in Punycode as Cloudflare holds them, and its content as the zone holds it. A declared name
//! may write its labels in Unicode. A held value agrees with a declared one, as each kind's
//! state is normalised:
//! the host name of a CNAME, MX, NS or PTR up to case and one trailing dot, a TXT up to quoting
//! and splitting into 255-byte strings, an AAAA up to address notation, a setting's value as
//! JSON, and a bot management field the zone's plan does not hold as agreeing. A declared record
//! is refused where Cloudflare's API refuses it whatever the zone's plan: `proxied = true` of a
//! type it does not proxy or with a TTL other than 1, and a TTL or a priority outside its range.
//! A record is changed by overwriting it whole, so its comment and tags are kept; a proxied
//! record's TTL is 1. A setting is patched with its typed value and never deleted, and read by
//! its id where the zone's list leaves it out. Bot management takes the fields Cloudflare's
//! reference names writable, each with the values it lists ([`BotManagement`]), and is put with
//! the fields that change alone, `ai_agents` with its held agents under the declared ones. A
//! zone on Cloudflare's per-category AI controls accepts `ai_bots_protection` and keeps its held
//! value, which the apply's check after the change reports as kept. A client looks its zone up
//! once. A request is sent again as [`http::retry`] says.

use std::fmt;

use reqwest::{Method, RequestBuilder};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde_json::Value as Json;
use tokio::sync::OnceCell;

use crate::http::{self, Call, Failure, Unseen};

mod dns;
pub mod kinds;
pub mod r2;
mod zone;

pub use dns::Record;
use dns::normal;
pub(crate) use dns::{COMMENT_LENGTH, CONTENT};
pub use kinds::Cloudflare;

/// Cloudflare's API.
pub(crate) const API: &str = "https://api.cloudflare.com/client/v4/";

/// How many objects one page of a list holds.
const PER_PAGE: u32 = 100;

/// A Cloudflare answer: its result, and a list's paging, beside its success and messages.
#[derive(Debug, Deserialize)]
struct Answer<T> {
    result: T,
    result_info: Option<ResultInfo>,
}

impl<T: http::Answer> http::Answer for Answer<T> {
    const IGNORED: &'static [&'static str] = &["success", "errors", "messages"];

    fn ignore(value: &mut Json) {
        http::without(value, Self::IGNORED);
        if let Some(result) = value.get_mut("result") {
            T::ignore(result);
        }
        if let Some(info) = value.get_mut("result_info") {
            ResultInfo::ignore(info);
        }
    }
}

/// A list's paging.
#[derive(Debug, Default, Deserialize)]
struct ResultInfo {
    per_page: Option<u32>,
    total_count: Option<u32>,
    total_pages: Option<u32>,
}

impl http::Answer for ResultInfo {
    const IGNORED: &'static [&'static str] = &["page", "count"];
}

impl ResultInfo {
    /// Returns whether `page`, numbered from 1, is known to be the list's last: by its total
    /// pages, or by its total count and page size. Without either, the list ends at an empty page.
    fn is_last(&self, page: u32) -> bool {
        match (self.total_pages, self.total_count, self.per_page) {
            (Some(pages), ..) => page >= pages,
            (None, Some(total), Some(size)) => page.saturating_mul(size) >= total,
            _ => false,
        }
    }
}

/// A zone, as far as its id and name.
#[derive(Debug, Deserialize)]
struct CloudflareZone {
    id: String,
    name: Option<String>,
}

impl http::Answer for CloudflareZone {}

/// One account's client: its token, its zone, whose id it looks up once, and the id of the
/// locket whose marked records it reads.
pub(crate) struct Client {
    http: reqwest::Client,
    token: SecretString,
    zone: String,
    id: OnceCell<String>,
    api: String,
    owner: Option<String>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("cloudflare::Client")
            .field("zone", &self.zone)
            .finish_non_exhaustive()
    }
}

/// Cloudflare's API, which a zone's client and the account's call alike.
pub(super) struct Api;

impl http::Api for Api {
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
}

impl Client {
    /// Returns the client of the zone `zone` against the API at `api`.
    pub(crate) fn at(zone: &str, token: SecretString, api: &str) -> Client {
        Client {
            http: http::client(),
            token,
            zone: zone.to_owned(),
            id: OnceCell::new(),
            api: api.to_owned(),
            owner: None,
        }
    }

    /// Returns the client reading the records `owner`, a locket's id, marks.
    pub(crate) fn owned_by(self, owner: Option<&str>) -> Client {
        Client {
            owner: owner.map(str::to_owned),
            ..self
        }
    }

    /// Returns the request of `method` to `path` of the API, carrying the token.
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = format!("{}{path}", self.api);
        self.http
            .request(method, url)
            .bearer_auth(self.token.expose_secret())
    }

    /// Sends `request` as [`http::call`] does, and reads the answer's result as `T`, with the
    /// answer's paging and the paths of its members locket does not read.
    async fn send<T: http::Answer>(request: RequestBuilder) -> Call<(T, ResultInfo, Unseen)> {
        let (answer, unseen): (Answer<T>, _) = http::call::<Api, _>(request).await?;
        let info = answer.result_info.unwrap_or_default();
        Ok((answer.result, info, unseen))
    }

    /// Returns every object of the list at `path`, page by page, until a page is empty or the
    /// answer names it the last, with the paths of the pages' members locket does not read.
    async fn list<T: http::Answer>(&self, path: &str) -> Call<(Vec<T>, Unseen)> {
        let mut items = Vec::new();
        let mut unseen = Unseen::new();
        for page in 1.. {
            let query = [
                ("per_page", PER_PAGE.to_string()),
                ("page", page.to_string()),
            ];
            let request = self.request(Method::GET, path).query(&query);
            let (found, info, unread): (Vec<T>, _, _) = Client::send(request).await?;
            unseen.extend(unread);
            let empty = found.is_empty();
            items.extend(found);
            if empty || info.is_last(page) {
                break;
            }
        }
        Ok((items, unseen))
    }

    /// Returns the id of the zone named as the client's: a refusal when the token reaches no zone
    /// of that name or more than one.
    async fn lookup(&self) -> Call<String> {
        let zone = &self.zone;
        let request = self.request(Method::GET, "zones").query(&[("name", zone)]);
        let (zones, _, _): (Vec<CloudflareZone>, _, _) = Client::send(request).await?;
        let named: Vec<CloudflareZone> = zones
            .into_iter()
            .filter(|found| {
                found
                    .name
                    .as_deref()
                    .is_none_or(|name| normal(name) == *zone)
            })
            .collect();
        match named.as_slice() {
            [] => Err(Failure::Refused(format!("zone `{zone}` not found"))),
            [found] => Ok(found.id.clone()),
            found => Err(Failure::Refused(format!(
                "duplicate zone `{zone}`: {} found",
                found.len()
            ))),
        }
    }

    /// Returns the id of the client's zone, looked up by the first call that needs it.
    async fn zone_id(&self) -> Call<&str> {
        self.id
            .get_or_try_init(|| self.lookup())
            .await
            .map(String::as_str)
    }
}
