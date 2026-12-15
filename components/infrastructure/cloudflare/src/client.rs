//! Cloudflare's API, called with the provider's token.

use std::fmt;

use bytes::Bytes;
use http::{Method, StatusCode};
use infrastructure::http::Answer;
use locket::schema::{Error, Result};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::Value;

use crate::wire::{self, DnsRecord, Envelope, Setting, WriteRecord, Zone};

/// Cloudflare's API.
const API: &str = "https://api.cloudflare.com/client/v4/";

/// The number of objects requested per page of a list, which is the maximum Cloudflare allows
/// for a list of zones.
const PER_PAGE: &str = "50";

/// A client for Cloudflare's API, authenticated with the account's token.
pub(crate) struct Client {
    token: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

impl Client {
    /// Creates a client that authenticates with the API token `token`.
    pub(crate) fn new(token: String) -> Client {
        Client { token }
    }

    /// Sends `method` to `path` with `query` and `body`, and returns the response regardless of
    /// its status.
    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Bytes,
    ) -> Result<Answer> {
        let mut url = url::Url::parse(API)
            .expect("Cloudflare's API is a URL")
            .join(path)
            .map_err(|_| Error::Reject(format!("invalid path `{path}`")))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let request = infrastructure::http::request(method, url.as_str(), &self.token, body)?;
        infrastructure::http::send(request).await
    }

    /// Sends `method` to `path` with `query` and `body`, and returns the decoded response.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Bytes,
    ) -> Result<Envelope<T>> {
        self.send(method, path, query, body)
            .await?
            .success(wire::reason)?
            .json()
    }

    /// Returns every object of the list at `path`, page by page.
    async fn pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        let mut items = Vec::new();
        let mut page = 1u32;
        loop {
            let number = page.to_string();
            let query = [("per_page", PER_PAGE), ("page", number.as_str())];
            let answer: Envelope<Vec<T>> =
                self.call(Method::GET, path, &query, Bytes::new()).await?;
            let empty = answer.result.is_empty();
            items.extend(answer.result);
            let pages = answer.result_info.and_then(|info| info.total_pages);
            if empty || pages.is_none_or(|pages| page >= pages) {
                return Ok(items);
            }
            page += 1;
        }
    }

    /// Returns the zone named `name` that the token has access to.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if the token has no access to a zone of that name.
    pub(crate) async fn zone(&self, name: &str) -> Result<Zone> {
        let query = [("name", name)];
        let answer: Envelope<Vec<Zone>> = self
            .call(Method::GET, "zones", &query, Bytes::new())
            .await?;
        let named = |zone: &Zone| zone.name.trim_end_matches('.').eq_ignore_ascii_case(name);
        answer
            .result
            .into_iter()
            .find(named)
            .ok_or_else(|| Error::Reject(format!("token has no access to zone `{name}`")))
    }

    /// Returns the settings of the zone with id `zone`, as listed by Cloudflare.
    pub(crate) async fn settings(&self, zone: &str) -> Result<Vec<Setting>> {
        let path = format!("zones/{zone}/settings");
        Ok(self
            .call(Method::GET, &path, &[], Bytes::new())
            .await?
            .result)
    }

    /// Returns the setting `id` of the zone `zone`, or `None` if the zone has no such setting.
    pub(crate) async fn setting(&self, zone: &str, id: &str) -> Result<Option<Setting>> {
        let path = format!("zones/{zone}/settings/{id}");
        let answer = self.send(Method::GET, &path, &[], Bytes::new()).await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let answer: Envelope<Setting> = answer.success(wire::reason)?.json()?;
        Ok(Some(answer.result))
    }

    /// Sets the setting `id` of the zone `zone` to `value`, and returns the setting as Cloudflare
    /// stores it.
    pub(crate) async fn set_setting(&self, zone: &str, id: &str, value: &Value) -> Result<Setting> {
        let path = format!("zones/{zone}/settings/{id}");
        let body = infrastructure::http::json(&serde_json::json!({ "value": value }));
        Ok(self.call(Method::PATCH, &path, &[], body).await?.result)
    }

    /// Returns the bot management fields of the zone `zone`, as Cloudflare stores them.
    pub(crate) async fn bot_management(&self, zone: &str) -> Result<Value> {
        let path = format!("zones/{zone}/bot_management");
        Ok(self
            .call(Method::GET, &path, &[], Bytes::new())
            .await?
            .result)
    }

    /// Writes `fields` to the bot management of the zone `zone`, and returns the fields as
    /// Cloudflare stores them afterwards.
    pub(crate) async fn put_bot_management(&self, zone: &str, fields: &Value) -> Result<Value> {
        let path = format!("zones/{zone}/bot_management");
        let body = infrastructure::http::json(fields);
        Ok(self.call(Method::PUT, &path, &[], body).await?.result)
    }

    /// Returns the DNS records of the zone with id `zone`.
    pub(crate) async fn records(&self, zone: &str) -> Result<Vec<DnsRecord>> {
        self.pages(&format!("zones/{zone}/dns_records")).await
    }

    /// Creates `record` in the zone `zone`, and returns the record as Cloudflare stores it.
    pub(crate) async fn create_record(
        &self,
        zone: &str,
        record: &WriteRecord,
    ) -> Result<DnsRecord> {
        let path = format!("zones/{zone}/dns_records");
        let body = infrastructure::http::json(record);
        Ok(self.call(Method::POST, &path, &[], body).await?.result)
    }

    /// Changes the record `id` of the zone `zone` to `record`, and returns the record as
    /// Cloudflare stores it.
    pub(crate) async fn change_record(
        &self,
        zone: &str,
        id: &str,
        record: &WriteRecord,
    ) -> Result<DnsRecord> {
        let path = format!("zones/{zone}/dns_records/{id}");
        let body = infrastructure::http::json(record);
        Ok(self.call(Method::PATCH, &path, &[], body).await?.result)
    }

    /// Deletes the record `id` of the zone `zone`.
    pub(crate) async fn delete_record(&self, zone: &str, id: &str) -> Result<()> {
        let path = format!("zones/{zone}/dns_records/{id}");
        let _: Envelope<IgnoredAny> = self.call(Method::DELETE, &path, &[], Bytes::new()).await?;
        Ok(())
    }
}
