//! Cloudflare's API, called with the provider's token.

use std::fmt;

use bytes::Bytes;
use http::{Method, StatusCode};
use infrastructure::http::Answer;
use locket::schema::Result;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::Value;
use url::Url;

use crate::error::Error;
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

    /// Sends `method` to the API's `path` with `query` and `body`, and returns the response
    /// regardless of its status.
    async fn send(
        &self,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
        body: Bytes,
    ) -> Result<Answer> {
        let url = url(path, query);
        let request = infrastructure::http::request(method, url.as_str(), &self.token, body)?;
        Ok(infrastructure::http::send(request).await?)
    }

    /// Sends `method` to the API's `path` with `query` and `body`, and returns the decoded
    /// response.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
        body: Bytes,
    ) -> Result<Envelope<T>> {
        let answer = self.send(method, path, query, body).await?;
        Ok(answer.success(wire::reason)?.json()?)
    }

    /// Returns every object of the list at the API's `path`, page by page.
    async fn pages<T: DeserializeOwned>(&self, path: &[&str]) -> Result<Vec<T>> {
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
    /// [`Error::Inaccessible`] if the token has no access to a zone of that name.
    pub(crate) async fn zone(&self, name: &str) -> Result<Zone> {
        let query = [("name", name)];
        let answer: Envelope<Vec<Zone>> = self
            .call(Method::GET, &["zones"], &query, Bytes::new())
            .await?;
        Ok(named(answer.result, name)?)
    }

    /// Returns the settings of the zone with id `zone`, as listed by Cloudflare.
    pub(crate) async fn settings(&self, zone: &str) -> Result<Vec<Setting>> {
        let path = ["zones", zone, "settings"];
        Ok(self
            .call(Method::GET, &path, &[], Bytes::new())
            .await?
            .result)
    }

    /// Returns the setting `id` of the zone `zone`, or `None` if the zone has no such setting.
    pub(crate) async fn setting(&self, zone: &str, id: &str) -> Result<Option<Setting>> {
        let path = ["zones", zone, "settings", id];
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
        let path = ["zones", zone, "settings", id];
        let body = infrastructure::http::json(&serde_json::json!({ "value": value }));
        Ok(self.call(Method::PATCH, &path, &[], body).await?.result)
    }

    /// Returns the bot management fields of the zone `zone`, as Cloudflare stores them.
    pub(crate) async fn bot_management(&self, zone: &str) -> Result<Value> {
        let path = ["zones", zone, "bot_management"];
        Ok(self
            .call(Method::GET, &path, &[], Bytes::new())
            .await?
            .result)
    }

    /// Writes `fields` to the bot management of the zone `zone`, and returns the fields as
    /// Cloudflare stores them afterwards.
    pub(crate) async fn put_bot_management(&self, zone: &str, fields: &Value) -> Result<Value> {
        let path = ["zones", zone, "bot_management"];
        let body = infrastructure::http::json(fields);
        Ok(self.call(Method::PUT, &path, &[], body).await?.result)
    }

    /// Returns the DNS records of the zone with id `zone`.
    pub(crate) async fn records(&self, zone: &str) -> Result<Vec<DnsRecord>> {
        self.pages(&["zones", zone, "dns_records"]).await
    }

    /// Creates `record` in the zone `zone`, and returns the record as Cloudflare stores it.
    pub(crate) async fn create_record(
        &self,
        zone: &str,
        record: &WriteRecord,
    ) -> Result<DnsRecord> {
        let path = ["zones", zone, "dns_records"];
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
        let path = ["zones", zone, "dns_records", id];
        let body = infrastructure::http::json(record);
        Ok(self.call(Method::PATCH, &path, &[], body).await?.result)
    }

    /// Deletes the record `id` of the zone `zone`.
    pub(crate) async fn delete_record(&self, zone: &str, id: &str) -> Result<()> {
        let path = ["zones", zone, "dns_records", id];
        let _: Envelope<IgnoredAny> = self.call(Method::DELETE, &path, &[], Bytes::new()).await?;
        Ok(())
    }
}

/// Returns the URL of the API's `path` with `query`. Each segment of `path` is one segment of the
/// URL, with any `/`, `?` or `%` in it percent-encoded.
fn url(path: &[&str], query: &[(&str, &str)]) -> Url {
    let mut url = Url::parse(API).expect("Cloudflare's API is a URL");
    (url.path_segments_mut())
        .expect("Cloudflare's API is a URL with a path")
        .pop_if_empty()
        .extend(path);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    url
}

/// Returns the zone of `zones` named `name`, ignoring case and a trailing dot.
///
/// # Errors
///
/// [`Error::Inaccessible`] if no zone of `zones` has that name.
fn named(zones: Vec<Zone>, name: &str) -> std::result::Result<Zone, Error> {
    let named = |zone: &Zone| zone.name.trim_end_matches('.').eq_ignore_ascii_case(name);
    zones
        .into_iter()
        .find(named)
        .ok_or_else(|| Error::Inaccessible {
            zone: name.to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::{named, url};
    use crate::error::Error;
    use crate::wire::Zone;

    #[test]
    fn a_zone_the_token_has_no_access_to_is_refused() {
        let listed = vec![Zone {
            id: "023e105f4ecef8ad9ca31a8372d0c353".to_owned(),
            name: "example.org.uk".to_owned(),
        }];
        assert_matches!(
            named(listed, "example.org"),
            Err(Error::Inaccessible { zone }) if zone == "example.org"
        );
    }

    #[test]
    fn a_setting_id_is_one_segment_of_the_path() {
        let url = url(&["zones", "023e", "settings", "../dns_records?page=2"], &[]);
        assert_eq!(
            url.as_str(),
            "https://api.cloudflare.com/client/v4/zones/023e/settings/..%2Fdns_records%3Fpage=2"
        );
    }
}
