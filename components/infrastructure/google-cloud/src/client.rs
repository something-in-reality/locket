//! Calls to Google's APIs with the service account's access token: the JSON APIs of Compute
//! Engine and Cloud Storage, and Cloud Storage's resumable upload. Each that writes takes the [`Permit`]
//! of the maker's loop.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use infrastructure::http::Answer;
use locket::schema::Transient as _;
use maker::Permit;
use serde::de::{DeserializeOwned, IgnoredAny};

use crate::auth;
use crate::error::{Error, Result};
use crate::wire::{self, Items, Key, Longrunning, Operation, Page, Token};

/// Compute Engine's API.
const COMPUTE: &str = "https://compute.googleapis.com/compute/v1/";

/// Cloud Storage's JSON API.
pub(crate) const STORAGE: &str = "https://storage.googleapis.com/storage/v1/";

/// Cloud Storage's upload API.
const UPLOAD: &str = "https://storage.googleapis.com/upload/storage/v1/";

/// Workload Identity Federation's API.
pub(crate) const IAM: &str = "https://iam.googleapis.com/v1/";

/// A long-running operation of one of Google's APIs, which [`Client::finish`] polls until it
/// finishes.
pub(crate) trait Running: DeserializeOwned {
    /// The waits of its polls, which end the wait for it once they end: before each poll where a
    /// poll answers at once ([`Running::WAITS`]), and before a poll that failed transiently is
    /// sent again. The operation runs on meanwhile.
    const POLLS: ExponentialBuilder;

    /// Whether a poll answers only once the operation finishes, or after a deadline the API
    /// sets.
    const WAITS: bool;

    /// Returns whether it has finished.
    fn finished(&self) -> bool;

    /// Returns the method and URL of the request that polls it, whose answer is the operation.
    fn poll(&self) -> (Method, String);

    /// Returns its name, its URL or its name in its API.
    fn name(&self) -> &str;

    /// Returns a message of the errors it finished with, or `None` if it finished without.
    fn failure(&self) -> Option<String>;
}

impl Running for Operation {
    /// Thirty polls, each a `wait` that Compute Engine answers within two minutes, so an
    /// operation is waited for about an hour; a poll that fails transiently is sent again after
    /// one second, doubled up to eight.
    const POLLS: ExponentialBuilder = ExponentialBuilder::new()
        .with_min_delay(Duration::from_secs(1))
        .with_max_delay(Duration::from_secs(8))
        .with_max_times(30);

    const WAITS: bool = true;

    fn finished(&self) -> bool {
        self.status == "DONE"
    }

    fn poll(&self) -> (Method, String) {
        let path = (self.self_link.split_once("/compute/v1/")).map_or("", |(_, path)| path);
        (Method::POST, format!("{COMPUTE}{path}/wait"))
    }

    fn name(&self) -> &str {
        &self.self_link
    }

    /// Returns each error of the finished operation as `<code>: <message>`.
    fn failure(&self) -> Option<String> {
        let errors = &self.error.as_ref()?.errors;
        let errors: Vec<String> = errors
            .iter()
            .map(|error| format!("{}: {}", error.code, error.message))
            .collect();
        (!errors.is_empty()).then(|| errors.join("; "))
    }
}

impl Running for Longrunning {
    /// A poll every two seconds, ninety times.
    const POLLS: ExponentialBuilder = ExponentialBuilder::new()
        .with_min_delay(Duration::from_secs(2))
        .with_max_delay(Duration::from_secs(2))
        .with_factor(1.0)
        .with_max_times(90);

    const WAITS: bool = false;

    fn finished(&self) -> bool {
        self.done
    }

    fn poll(&self) -> (Method, String) {
        (Method::GET, format!("{IAM}{}", self.name))
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn failure(&self) -> Option<String> {
        self.error.as_ref().map(|status| status.message.clone())
    }
}

/// A client of the project's APIs, authenticated as the service account.
pub(crate) struct Client {
    project: String,
    key: Key,
    /// The service account's access token while it may be used, with the client of Google's
    /// APIs that sends it.
    api: RefCell<Option<(auth::Access, Rc<infrastructure::http::Client>)>>,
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
            api: RefCell::default(),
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

    /// Returns the URL of the project's aggregated list of `collection` in Compute Engine's API,
    /// which says of each scope that it cannot list that it is missing ([`Page::into_items`]).
    pub(crate) fn aggregated(&self, collection: &str) -> String {
        self.compute(&format!(
            "aggregated/{collection}?returnPartialSuccess=true"
        ))
    }

    /// Returns the client of Google's APIs that sends the service account's access token. The
    /// token is obtained on the first call, and the client reused until shortly before the token
    /// expires ([`auth::Access::at`]), when another replaces both.
    async fn api(&self) -> Result<Rc<infrastructure::http::Client>> {
        let now = u64::try_from(wasip3::clocks::system_clock::now().seconds).unwrap_or(0);
        if let Some((access, api)) = self.api.borrow().as_ref()
            && access.at(now).is_some()
        {
            return Ok(Rc::clone(api));
        }
        let assertion = auth::assertion(&self.key, now)?;
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", auth::GRANT)
            .append_pair("assertion", &assertion)
            .finish();
        let form_type = HeaderValue::from_static("application/x-www-form-urlencoded");
        let exchange = infrastructure::http::Client::unauthenticated(wire::reason)
            .header(header::CONTENT_TYPE, form_type);
        let token: Token =
            (exchange.call(Method::POST, &self.key.token_uri, Bytes::from(form))).await?;
        let api = Rc::new(infrastructure::http::Client::new(
            token.access_token.clone(),
            wire::reason,
        ));
        *self.api.borrow_mut() = Some((auth::Access::new(token, now), Rc::clone(&api)));
        Ok(api)
    }

    /// Sends `method` to `url` with `body`, JSON or empty, and returns the parsed response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Infrastructure`] if the request fails, or the response is an error or not JSON of
    /// type `T`.
    async fn call<T: DeserializeOwned>(&self, method: Method, url: &str, body: Bytes) -> Result<T> {
        Ok(self.api().await?.call(method, url, body).await?)
    }

    /// Writes `body`, JSON or empty, to `url` with `method`.
    pub(crate) async fn write(
        &self,
        _: &Permit,
        method: Method,
        url: &str,
        body: Bytes,
    ) -> Result<()> {
        let _: IgnoredAny = self.call(method, url, body).await?;
        Ok(())
    }

    /// Returns the object at `url`, or `None` if it does not exist.
    pub(crate) async fn find<T: DeserializeOwned>(&self, url: &str) -> Result<Option<T>> {
        Ok(self.api().await?.find(url).await?)
    }

    /// Deletes `url`. Succeeds if it does not exist.
    pub(crate) async fn remove(&self, _: &Permit, url: &str) -> Result<()> {
        Ok(self.api().await?.remove(url).await?)
    }

    /// Sends `method` to `url` with `body`, and waits for the resulting operation to finish
    /// ([`Client::finish`]).
    pub(crate) async fn operate<O: Running>(
        &self,
        _: &Permit,
        method: Method,
        url: &str,
        body: Bytes,
    ) -> Result<()> {
        self.finish::<O>(self.call(method, url, body).await?).await
    }

    /// Deletes the Compute Engine object at `url` and waits for the operation to finish. Succeeds
    /// if the object does not exist.
    pub(crate) async fn delete(&self, _: &Permit, url: &str) -> Result<()> {
        let answer = (self.api().await?)
            .send(Method::DELETE, url, Bytes::new())
            .await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        self.finish::<Operation>(answer.success(wire::reason)?.json()?)
            .await
    }

    /// Waits for `operation` to finish, polling it after each wait of [`Running::POLLS`] where a
    /// poll answers at once, and sending again a poll that fails transiently.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Operation`] with the errors reported by the finished operation, the error
    /// of a poll that fails for good, and [`Error::Unfinished`] once [`Running::POLLS`] ends with
    /// the operation running.
    pub(crate) async fn finish<O: Running>(&self, mut operation: O) -> Result<()> {
        let mut polls = O::POLLS.build();
        while !operation.finished() {
            let wait =
                (polls.next()).ok_or_else(|| Error::Unfinished(operation.name().to_owned()))?;
            if !O::WAITS {
                locket::sleep(wait).await;
            }
            let (method, url) = operation.poll();
            match self.call(method, &url, Bytes::new()).await {
                Ok(polled) => operation = polled,
                Err(error) if !error.is_transient() => return Err(error),
                Err(_) if O::WAITS => locket::sleep(wait).await,
                Err(_) => {}
            }
        }
        operation
            .failure()
            .map_or(Ok(()), |failure| Err(Error::Operation(failure)))
    }

    /// Returns every item of the list at `url`, reading it page by page.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Url`] if `url` is not a URL, [`Error::Unlisted`] if the list lacks items that the
    /// project may have, and the errors of [`Client::call`].
    pub(crate) async fn list<I: Items>(&self, url: &str) -> Result<Vec<I::Item>> {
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
            let page: Page<I> = self.call(Method::GET, next.as_str(), Bytes::new()).await?;
            token = page
                .next_page_token
                .clone()
                .filter(|token| !token.is_empty());
            items.extend(page.into_items()?);
            if token.is_none() {
                return Ok(items);
            }
        }
    }

    /// Begins a resumable upload of the object `object`, of `media_type`, to the bucket `bucket`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Session`] if Cloud Storage answers without a session URL that is a URI.
    pub(crate) async fn upload(
        &self,
        _: &Permit,
        bucket: &str,
        object: &str,
        media_type: &str,
    ) -> Result<Upload> {
        let mut url = url::Url::parse(&format!("{UPLOAD}b/{bucket}/o"))
            .expect("Cloud Storage's upload API is a URL");
        url.query_pairs_mut()
            .append_pair("uploadType", "resumable")
            .append_pair("name", object);
        let media_type =
            HeaderValue::from_str(media_type).map_err(|source| infrastructure::Error::Invalid {
                uri: url.to_string(),
                source: source.into(),
            })?;
        let api = (*self.api().await?).clone();
        let api = api.header(HeaderName::from_static("x-upload-content-type"), media_type);
        let answer =
            (api.send(Method::POST, url.as_str(), Bytes::new()).await?).success(wire::reason)?;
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

    /// Sends the upload's next `bytes`, which must not be empty, and whose length must be a
    /// multiple of [`Upload::QUANTUM`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Partial`] if Cloud Storage stores only part of the bytes.
    pub(crate) async fn put(&mut self, bytes: Vec<u8>) -> Result<()> {
        self.sent(bytes, false).await
    }

    /// Sends the upload's last `bytes`, which must not be empty, and ends it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Partial`] if Cloud Storage stores only part of the bytes.
    pub(crate) async fn finish(mut self, bytes: Vec<u8>) -> Result<()> {
        self.sent(bytes, true).await
    }

    /// Sends the upload's next `bytes`, the last if `last` is set ([`Upload::put`],
    /// [`Upload::finish`]).
    async fn sent(&mut self, bytes: Vec<u8>, last: bool) -> Result<()> {
        let end = self.sent + bytes.len() as u64;
        let total = if last { end.to_string() } else { "*".into() };
        let range = format!("bytes {}-{}/{total}", self.sent, end - 1);
        let range = HeaderValue::from_str(&range).expect("a range is ASCII");
        let session = infrastructure::http::Client::unauthenticated(wire::reason)
            .header(header::CONTENT_RANGE, range);
        let url = self.session.to_string();
        let answer = session.send(Method::PUT, &url, Bytes::from(bytes)).await?;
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
