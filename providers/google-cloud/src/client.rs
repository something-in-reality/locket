//! Calls to Google's APIs with the service account's access token: the JSON APIs, and Cloud Storage's
//! resumable upload.

use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use bytes::Bytes;
use controller::Permit;
use futures::lock::Mutex;
use http::{HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use locket::schema::Transient as _;
use provider::http::Answer;
use serde::de::{DeserializeOwned, IgnoredAny};

use crate::auth::{self, Access};
use crate::error::{Error, Result};
use crate::wire::{self, Items, Key, Longrunning, Operation, Page, Token};

const COMPUTE: &str = "https://compute.googleapis.com/compute/v1/";

pub(crate) const STORAGE: &str = "https://storage.googleapis.com/storage/v1/";

const UPLOAD: &str = "https://storage.googleapis.com/upload/storage/v1/";

/// Workload Identity Federation's API.
pub(crate) const IAM: &str = "https://iam.googleapis.com/v1/";

/// A long-running operation of one of Google's APIs.
pub(crate) trait Running: DeserializeOwned {
    /// The waits before each poll, or, where a poll itself [waits](Running::WAITS), before one that failed
    /// is sent again. The operation runs on after the last.
    const POLLS: ExponentialBuilder;

    /// Whether a poll answers only once the operation finishes, or after a deadline of the API's.
    const WAITS: bool;

    fn finished(&self) -> bool;

    /// Returns the request whose answer is the operation as it is then.
    fn poll(&self) -> (Method, String);

    fn name(&self) -> &str;

    fn failure(&self) -> Option<String>;
}

impl Running for Operation {
    /// Each poll is a `wait`, which Compute Engine answers within two minutes, so they last about an hour.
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

pub(crate) struct Client {
    project: String,
    key: Key,
    /// The access token in use, which the clients share.
    access: Rc<Mutex<Option<Rc<Access>>>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("project", &self.project)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub(crate) fn new(project: String, key: Key, access: Rc<Mutex<Option<Rc<Access>>>>) -> Client {
        Client {
            project,
            key,
            access,
        }
    }

    pub(crate) fn project(&self) -> &str {
        &self.project
    }

    pub(crate) fn compute(&self, path: &str) -> String {
        format!("{COMPUTE}projects/{}/{path}", self.project)
    }

    /// Returns the URL of the aggregated list of `collection`, which says of each scope that it cannot list
    /// that it is missing.
    pub(crate) fn aggregated(&self, collection: &str) -> String {
        self.compute(&format!(
            "aggregated/{collection}?returnPartialSuccess=true"
        ))
    }

    /// Returns the access token, which another replaces shortly before it expires. Who asks while that is
    /// fetched waits for it.
    async fn access(&self) -> Result<Rc<Access>> {
        let now = u64::try_from(wasip3::clocks::system_clock::now().seconds).unwrap_or(0);
        let mut held = self.access.lock().await;
        if let Some(access) = held
            .as_ref()
            .filter(|access| access.is_usable(&self.key, now))
        {
            return Ok(Rc::clone(access));
        }
        let assertion = auth::assertion(&self.key, now)?;
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", auth::GRANT)
            .append_pair("assertion", &assertion)
            .finish();
        let form_type = HeaderValue::from_static("application/x-www-form-urlencoded");
        let exchange = provider::http::Client::unauthenticated(wire::reason)
            .header(header::CONTENT_TYPE, form_type);
        let token: Token =
            (exchange.call(Method::POST, &self.key.token_uri, Bytes::from(form))).await?;
        let access = Rc::new(Access::new(self.key.clone(), token, now));
        *held = Some(Rc::clone(&access));
        Ok(access)
    }

    /// Makes `request` with the access token, and once more with a new one where Google refuses that, as
    /// one that was revoked.
    async fn ask<T>(
        &self,
        request: impl AsyncFn(provider::http::Client) -> Result<T, provider::Error>,
    ) -> Result<T> {
        let used = self.access().await?;
        match request(used.api.clone()).await {
            Err(provider::Error::Status {
                status: StatusCode::UNAUTHORIZED,
                ..
            }) => {
                // Another request that was refused with it may have replaced it already.
                let mut held = self.access.lock().await;
                held.take_if(|held| Rc::ptr_eq(held, &used));
                drop(held);
                Ok(request(self.access().await?.api.clone()).await?)
            }
            answer => Ok(answer?),
        }
    }

    async fn call<T: DeserializeOwned>(&self, method: Method, url: &str, body: Bytes) -> Result<T> {
        self.ask(async |api| api.call(method.clone(), url, body.clone()).await)
            .await
    }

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

    pub(crate) async fn find<T: DeserializeOwned>(&self, url: &str) -> Result<Option<T>> {
        self.ask(async |api| api.find(url).await).await
    }

    pub(crate) async fn remove(&self, _: &Permit, url: &str) -> Result<()> {
        self.ask(async |api| api.remove(url).await).await
    }

    pub(crate) async fn operate<O: Running>(
        &self,
        _: &Permit,
        method: Method,
        url: &str,
        body: Bytes,
    ) -> Result<()> {
        self.finish::<O>(self.call(method, url, body).await?).await
    }

    /// Deletes the Compute Engine object at `url`, if it exists, and waits for the operation.
    pub(crate) async fn delete(&self, _: &Permit, url: &str) -> Result<()> {
        let delete = async |api: provider::http::Client| {
            let answer = api.send(Method::DELETE, url, Bytes::new()).await?;
            match answer.status {
                StatusCode::NOT_FOUND => Ok(None),
                _ => Ok(Some(answer.success(wire::reason)?.json()?)),
            }
        };
        match self.ask(delete).await? {
            Some(operation) => self.finish::<Operation>(operation).await,
            None => Ok(()),
        }
    }

    /// Waits for `operation` to finish.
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

    /// Begins a resumable upload of `object` to `bucket`.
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
            HeaderValue::from_str(media_type).map_err(|source| provider::Error::Invalid {
                uri: url.to_string(),
                source: source.into(),
            })?;
        let begin = async |api: provider::http::Client| {
            let name = HeaderName::from_static("x-upload-content-type");
            let api = api.header(name, media_type.clone());
            let answer = api.send(Method::POST, url.as_str(), Bytes::new()).await?;
            answer.success(wire::reason)
        };
        let answer = self.ask(begin).await?;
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

    /// Sends the upload's next `bytes`, not empty, and a multiple of [`Upload::QUANTUM`].
    pub(crate) async fn put(&mut self, bytes: Vec<u8>) -> Result<()> {
        self.sent(bytes, false).await
    }

    /// Sends the upload's last `bytes`, not empty, and ends it.
    pub(crate) async fn finish(mut self, bytes: Vec<u8>) -> Result<()> {
        self.sent(bytes, true).await
    }

    async fn sent(&mut self, bytes: Vec<u8>, last: bool) -> Result<()> {
        let end = self.sent + bytes.len() as u64;
        let total = if last { end.to_string() } else { "*".into() };
        let range = format!("bytes {}-{}/{total}", self.sent, end - 1);
        let range = HeaderValue::from_str(&range).expect("a range is ASCII");
        let session = provider::http::Client::unauthenticated(wire::reason)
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
