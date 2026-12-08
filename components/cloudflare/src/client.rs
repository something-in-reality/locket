//! Cloudflare's API, called with the account's token.

use std::fmt;

use bytes::Bytes;
use http::Method;
use http::header::HeaderValue;
use provider::Failure;
use serde::de::{DeserializeOwned, IgnoredAny};

use crate::wire::{self, DnsRecord, Envelope, NewBucket, R2Bucket, R2Buckets, WriteRecord, Zone};

/// Cloudflare's API.
const API: &str = "https://api.cloudflare.com/client/v4/";

/// The most objects one page of a list holds: the most Cloudflare lists of zones.
const PER_PAGE: &str = "50";

/// The most R2 buckets one page lists.
const BUCKETS_PER_PAGE: &str = "1000";

/// The header naming the jurisdiction an R2 request reaches.
const JURISDICTION: &str = "cf-r2-jurisdiction";

/// The header carrying the storage class an R2 bucket's change sets.
const STORAGE_CLASS: &str = "cf-r2-storage-class";

/// The account's API, reached with its token.
pub(crate) struct Client {
    token: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

impl Client {
    /// Returns the client of the account whose API token is `token`.
    pub(crate) fn new(token: String) -> Client {
        Client { token }
    }

    /// Sends `method` to `path` with `query`, `headers` and `body`, and returns the answer.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        headers: &[(&'static str, &str)],
        body: Bytes,
    ) -> Result<Envelope<T>, Failure> {
        let mut url = url::Url::parse(API)
            .expect("Cloudflare's API is a URL")
            .join(path)
            .map_err(|_| Failure::Refused(format!("invalid path `{path}`")))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = provider::http::request(method, url.as_str(), &self.token, body)?;
        for (name, value) in headers {
            let value = HeaderValue::from_str(value)
                .map_err(|_| Failure::Refused(format!("invalid `{name}` `{value}`")))?;
            request.headers_mut().insert(*name, value);
        }
        provider::http::send(request).await?.success(wire::message)?.json()
    }

    /// Returns every object of the list at `path`, page by page.
    async fn pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, Failure> {
        let mut items = Vec::new();
        let mut page = 1u32;
        loop {
            let number = page.to_string();
            let query = [("per_page", PER_PAGE), ("page", number.as_str())];
            let answer: Envelope<Vec<T>> = self.call(Method::GET, path, &query, &[], Bytes::new()).await?;
            let empty = answer.result.is_empty();
            items.extend(answer.result);
            let pages = answer.result_info.and_then(|info| info.total_pages);
            if empty || pages.is_none_or(|pages| page >= pages) {
                return Ok(items);
            }
            page += 1;
        }
    }

    /// Returns the zones the token reaches.
    pub(crate) async fn zones(&self) -> Result<Vec<Zone>, Failure> {
        self.pages("zones").await
    }

    /// Returns the DNS records of the zone `zone`, by its id.
    pub(crate) async fn records(&self, zone: &str) -> Result<Vec<DnsRecord>, Failure> {
        self.pages(&format!("zones/{zone}/dns_records")).await
    }

    /// Creates `record` in the zone `zone`, and returns it as Cloudflare holds it.
    pub(crate) async fn create_record(&self, zone: &str, record: &WriteRecord) -> Result<DnsRecord, Failure> {
        let path = format!("zones/{zone}/dns_records");
        let body = provider::http::json(record);
        Ok(self.call(Method::POST, &path, &[], &[], body).await?.result)
    }

    /// Changes the record `id` of the zone `zone` to `record`, and returns it as Cloudflare
    /// holds it.
    pub(crate) async fn change_record(&self, zone: &str, id: &str, record: &WriteRecord) -> Result<DnsRecord, Failure> {
        let path = format!("zones/{zone}/dns_records/{id}");
        let body = provider::http::json(record);
        Ok(self.call(Method::PATCH, &path, &[], &[], body).await?.result)
    }

    /// Deletes the record `id` of the zone `zone`.
    pub(crate) async fn delete_record(&self, zone: &str, id: &str) -> Result<(), Failure> {
        let path = format!("zones/{zone}/dns_records/{id}");
        let _: Envelope<IgnoredAny> = self.call(Method::DELETE, &path, &[], &[], Bytes::new()).await?;
        Ok(())
    }

    /// Returns the R2 buckets of the account `account` in `jurisdiction`, page by page.
    pub(crate) async fn buckets(&self, account: &str, jurisdiction: &str) -> Result<Vec<R2Bucket>, Failure> {
        let path = format!("accounts/{account}/r2/buckets");
        let mut buckets = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut query = vec![("per_page", BUCKETS_PER_PAGE)];
            query.extend(cursor.as_deref().map(|cursor| ("cursor", cursor)));
            let headers = [(JURISDICTION, jurisdiction)];
            let answer: Envelope<R2Buckets> =
                self.call(Method::GET, &path, &query, &headers, Bytes::new()).await?;
            let empty = answer.result.buckets.is_empty();
            buckets.extend(answer.result.buckets);
            cursor = answer.result_info.and_then(|info| info.cursor).filter(|cursor| !cursor.is_empty());
            if empty || cursor.is_none() {
                return Ok(buckets);
            }
        }
    }

    /// Creates `bucket` in `jurisdiction` of the account `account`, and returns it as Cloudflare
    /// holds it.
    pub(crate) async fn create_bucket(
        &self,
        account: &str,
        jurisdiction: &str,
        bucket: &NewBucket<'_>,
    ) -> Result<R2Bucket, Failure> {
        let path = format!("accounts/{account}/r2/buckets");
        let headers = [(JURISDICTION, jurisdiction)];
        let body = provider::http::json(bucket);
        Ok(self.call(Method::POST, &path, &[], &headers, body).await?.result)
    }

    /// Sets the storage class of new objects of the bucket `name` in `jurisdiction` of the
    /// account `account` to `class`.
    pub(crate) async fn set_storage_class(
        &self,
        account: &str,
        jurisdiction: &str,
        name: &str,
        class: &str,
    ) -> Result<(), Failure> {
        let path = format!("accounts/{account}/r2/buckets/{name}");
        let headers = [(JURISDICTION, jurisdiction), (STORAGE_CLASS, class)];
        let _: Envelope<IgnoredAny> = self.call(Method::PATCH, &path, &[], &headers, Bytes::new()).await?;
        Ok(())
    }
}
