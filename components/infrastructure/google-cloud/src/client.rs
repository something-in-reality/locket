//! Calls to Google's APIs with the service account's access token: the JSON APIs of Compute
//! Engine and Cloud Storage, and Cloud Storage's resumable upload.

use std::cell::RefCell;
use std::fmt;
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use bytes::Bytes;
use http::{HeaderValue, Method, StatusCode, Uri, header};
use infrastructure::http::Answer;
use locket::schema::Transient as _;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::auth;
use crate::error::{Error, Result};
use crate::wire::{self, AggregatedInstances, Instance, Key, Operation, Token};

/// Compute Engine's API.
const COMPUTE: &str = "https://compute.googleapis.com/compute/v1/";

/// Cloud Storage's JSON API.
pub(crate) const STORAGE: &str = "https://storage.googleapis.com/storage/v1/";

/// Cloud Storage's upload API.
const UPLOAD: &str = "https://storage.googleapis.com/upload/storage/v1/";

/// The polls of a Compute Engine operation, each a `wait` that Compute Engine answers within two
/// minutes: thirty, so an operation is waited for about an hour. A poll that fails transiently
/// is sent again after a wait of one second, doubled up to eight; the operation runs on
/// meanwhile.
const POLLS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(8))
    .with_max_times(30);

/// A client of the project's APIs, authenticated as the service account.
pub(crate) struct Client {
    project: String,
    key: Key,
    token: RefCell<Option<auth::Access>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("project", &self.project)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Creates a client of `project` that authenticates as the service account of `key`.
    pub(crate) fn new(project: String, key: Key) -> Client {
        Client {
            project,
            key,
            token: RefCell::default(),
        }
    }

    /// Returns the project's id.
    pub(crate) fn project(&self) -> &str {
        &self.project
    }

    /// Returns the URL of the project's `path` in Compute Engine's API.
    pub(crate) fn compute(&self, path: &str) -> String {
        format!("{COMPUTE}projects/{}/{path}", self.project)
    }

    /// Returns the service account's access token. The token is obtained on the first call, and
    /// reused until shortly before it expires ([`auth::Access::at`]), when another replaces it.
    async fn token(&self) -> Result<String> {
        let now = u64::try_from(wasip3::clocks::system_clock::now().seconds).unwrap_or(0);
        let cached = self
            .token
            .borrow()
            .as_ref()
            .and_then(|access| access.at(now).map(str::to_owned));
        if let Some(token) = cached {
            return Ok(token);
        }
        let assertion = auth::assertion(&self.key, now)?;
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", auth::GRANT)
            .append_pair("assertion", &assertion)
            .finish();
        let request = http::Request::builder()
            .method(Method::POST)
            .uri(&self.key.token_uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Bytes::from(form))
            .map_err(|source| infrastructure::http::Error::Invalid {
                uri: self.key.token_uri.clone(),
                source: source.into(),
            })?;
        let token: Token = infrastructure::http::send(request, wire::reason)
            .await?
            .success(wire::reason)?
            .json()?;
        let access = token.access_token.clone();
        *self.token.borrow_mut() = Some(auth::Access::new(token, now));
        Ok(access)
    }

    /// Returns a client of Google's APIs that authenticates with the service account's access
    /// token ([`Client::token`]).
    async fn api(&self) -> Result<infrastructure::http::Client> {
        let token = self.token().await?;
        Ok(infrastructure::http::Client::new(token, wire::reason))
    }

    /// Sends `method` to `url` with `body` as JSON, and returns the parsed response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] if the request fails, or the response is an error or not JSON of
    /// type `T`.
    pub(crate) async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        let body = body.map_or_else(Bytes::new, infrastructure::http::json);
        Ok(self.api().await?.call(method, url, body).await?)
    }

    /// Returns the object at `url`, or `None` if it does not exist.
    pub(crate) async fn find<T: DeserializeOwned>(&self, url: &str) -> Result<Option<T>> {
        Ok(self.api().await?.find(url).await?)
    }

    /// Deletes `url`. Succeeds if it does not exist.
    pub(crate) async fn remove(&self, url: &str) -> Result<()> {
        Ok(self.api().await?.remove(url).await?)
    }

    /// Sends `method` to `url` with `body`, and waits for the resulting operation to finish.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Operation`] with the errors reported by the finished operation.
    pub(crate) async fn operate(
        &self,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<()> {
        self.done(self.call(method, url, body).await?).await
    }

    /// Deletes the Compute Engine object at `url` and waits for the operation to finish. Succeeds
    /// if the object does not exist.
    pub(crate) async fn delete(&self, url: &str) -> Result<()> {
        let answer = (self.api().await?)
            .send(Method::DELETE, url, Bytes::new())
            .await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        self.done(answer.success(wire::reason)?.json()?).await
    }

    /// Waits for `operation` to finish, using Compute Engine's `wait` method, for at most
    /// [`POLLS`]. A poll that fails transiently is sent again after the wait [`POLLS`] gives.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Operation`] with the errors reported by the finished operation, the error
    /// of a poll that fails for good, and [`Error::Unfinished`] once [`POLLS`] ends with the
    /// operation running.
    async fn done(&self, mut operation: Operation) -> Result<()> {
        let mut polls = POLLS.build();
        while operation.status != Operation::DONE {
            let path = operation
                .self_link
                .split_once("/compute/v1/")
                .map_or("", |(_, path)| path);
            let wait = format!("{COMPUTE}{path}/wait");
            let after = polls
                .next()
                .ok_or_else(|| Error::Unfinished(operation.self_link.clone()))?;
            match self.call(Method::POST, &wait, None).await {
                Ok(polled) => operation = polled,
                Err(error) if error.is_transient() => locket::sleep(after).await,
                Err(error) => return Err(error),
            }
        }
        operation
            .failure()
            .map_or(Ok(()), |failure| Err(Error::Operation(failure)))
    }

    /// Returns every object in the list at `url`, reading it page by page. `page` extracts the
    /// items and the next page token from each page.
    pub(crate) async fn pages<P: DeserializeOwned, T>(
        &self,
        url: &str,
        page: impl Fn(P) -> (Vec<T>, Option<String>),
    ) -> Result<Vec<T>> {
        let mut items = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut next = url::Url::parse(url).map_err(|source| Error::Url {
                url: url.to_owned(),
                source,
            })?;
            if let Some(token) = &token {
                next.query_pairs_mut().append_pair("pageToken", token);
            }
            let (listed, after) = page(self.call(Method::GET, next.as_str(), None).await?);
            items.extend(listed);
            token = after.filter(|token| !token.is_empty());
            if token.is_none() {
                return Ok(items);
            }
        }
    }

    /// Returns the project's instances in every zone.
    pub(crate) async fn instances(&self) -> Result<Vec<Instance>> {
        let url = self.compute("aggregated/instances?returnPartialSuccess=true");
        self.pages(&url, |page: AggregatedInstances| {
            let instances = page
                .items
                .into_values()
                .flat_map(|scope| scope.instances)
                .collect();
            (instances, page.next_page_token)
        })
        .await
    }

    /// Returns the project's reserved addresses in every region.
    pub(crate) async fn addresses(&self) -> Result<Vec<wire::Address>> {
        let url = self.compute("aggregated/addresses?returnPartialSuccess=true");
        self.pages(&url, |page: wire::AggregatedAddresses| {
            let addresses = page
                .items
                .into_values()
                .flat_map(|scope| scope.addresses)
                .collect();
            (addresses, page.next_page_token)
        })
        .await
    }

    /// Returns the project's disks in every zone.
    pub(crate) async fn disks(&self) -> Result<Vec<wire::Disk>> {
        let url = self.compute("aggregated/disks?returnPartialSuccess=true");
        self.pages(&url, |page: wire::AggregatedDisks| {
            let disks = page
                .items
                .into_values()
                .flat_map(|scope| scope.disks)
                .collect();
            (disks, page.next_page_token)
        })
        .await
    }

    /// Returns the project's resource policies in every region.
    pub(crate) async fn policies(&self) -> Result<Vec<wire::ResourcePolicy>> {
        let url = self.compute("aggregated/resourcePolicies?returnPartialSuccess=true");
        self.pages(&url, |page: wire::AggregatedPolicies| {
            let policies = page
                .items
                .into_values()
                .flat_map(|scope| scope.resource_policies)
                .collect();
            (policies, page.next_page_token)
        })
        .await
    }

    /// Returns the project's images.
    pub(crate) async fn images(&self) -> Result<Vec<wire::Image>> {
        let url = self.compute("global/images");
        self.pages(&url, |page: wire::Images| {
            (page.items, page.next_page_token)
        })
        .await
    }

    /// Returns the project's firewall rules.
    pub(crate) async fn firewalls(&self) -> Result<Vec<wire::Firewall>> {
        let url = self.compute("global/firewalls");
        self.pages(&url, |page: wire::Firewalls| {
            (page.items, page.next_page_token)
        })
        .await
    }

    /// Returns the project's networks.
    pub(crate) async fn networks(&self) -> Result<Vec<wire::Network>> {
        let url = self.compute("global/networks");
        self.pages(&url, |page: wire::Networks| {
            (page.items, page.next_page_token)
        })
        .await
    }

    /// Returns the project's buckets.
    pub(crate) async fn buckets(&self) -> Result<Vec<wire::Bucket>> {
        let url = format!("{STORAGE}b?project={}", self.project);
        self.pages(&url, |page: wire::Buckets| {
            (page.items, page.next_page_token)
        })
        .await
    }

    /// Begins a resumable upload of the object `object`, of `media_type`, to the bucket `bucket`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Session`] if Cloud Storage answers without a session URL that is a URI.
    pub(crate) async fn upload(
        &self,
        bucket: &str,
        object: &str,
        media_type: &str,
    ) -> Result<Upload> {
        let mut url = url::Url::parse(&format!("{UPLOAD}b/{bucket}/o"))
            .expect("Cloud Storage's upload API is a URL");
        url.query_pairs_mut()
            .append_pair("uploadType", "resumable")
            .append_pair("name", object);
        let mut request = infrastructure::http::request(
            Method::POST,
            url.as_str(),
            &self.token().await?,
            Bytes::new(),
        )?;
        let media_type = HeaderValue::from_str(media_type).map_err(|source| {
            infrastructure::http::Error::Invalid {
                uri: url.to_string(),
                source: source.into(),
            }
        })?;
        request
            .headers_mut()
            .insert("x-upload-content-type", media_type);
        let answer = infrastructure::http::send(request, wire::reason)
            .await?
            .success(wire::reason)?;
        let location = answer.headers.get(header::LOCATION).ok_or(None);
        let session = location
            .and_then(|location| Uri::try_from(location.as_bytes()).map_err(Some))
            .map_err(|source| Error::Session {
                host: answer.host.clone(),
                source,
            })?;
        Ok(Upload { session, sent: 0 })
    }
}

/// A resumable upload: its session URL and the number of bytes sent.
pub(crate) struct Upload {
    session: Uri,
    sent: u64,
}

impl fmt::Debug for Upload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Upload")
            .field("sent", &self.sent)
            .finish_non_exhaustive()
    }
}

impl Upload {
    /// The size of which every chunk of an upload, except the last, must be a multiple.
    pub(crate) const QUANTUM: usize = 256 << 10;

    /// Sends the upload's next `bytes`, which must not be empty. Unless `last` is set, their
    /// length must be a multiple of [`Upload::QUANTUM`]; if `last` is set, they end the upload.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Partial`] if Cloud Storage stores only part of the bytes.
    pub(crate) async fn put(&mut self, bytes: Vec<u8>, last: bool) -> Result<()> {
        let end = self.sent + bytes.len() as u64;
        let total = if last { end.to_string() } else { "*".into() };
        let range = format!("bytes {}-{}/{total}", self.sent, end - 1);
        let request = http::Request::builder()
            .method(Method::PUT)
            .uri(self.session.clone())
            .header(header::CONTENT_RANGE, range)
            .body(Bytes::from(bytes))
            .expect("an upload's session is a URI and its range is ASCII");
        let answer = infrastructure::http::send(request, wire::reason).await?;
        let accepted = |answer: &Answer| {
            let range = answer
                .headers
                .get(header::RANGE)
                .and_then(|range| range.to_str().ok());
            range == Some(format!("bytes=0-{}", end - 1).as_str())
        };
        match answer.status {
            StatusCode::PERMANENT_REDIRECT if !last && accepted(&answer) => {}
            StatusCode::PERMANENT_REDIRECT => return Err(Error::Partial { host: answer.host }),
            _ => drop(answer.success(wire::reason)?),
        }
        self.sent = end;
        Ok(())
    }
}
