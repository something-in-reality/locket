use std::{collections::BTreeMap, io, slice, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{TryStreamExt as _, stream::try_unfold};
use http::{HeaderValue, StatusCode, Uri, header, uri::PathAndQuery};
use http_body::Frame;
use http_body_util::{BodyExt as _, StreamBody, combinators::UnsyncBoxBody};
use jiff::Timestamp;
use locket_core::{
    Answer, AppName, AppendError, Author, Batch, Blob, Event, HostName, Key, Log, Record, Request,
};
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::{Result, ensure};

use crate::blob;

/// The contents of a request or a response, which are read while they are transferred.
pub type Body = UnsyncBoxBody<Bytes, io::Error>;

/// The network, the clock and the randomness that apps use.
///
/// `locket host` implements it with the network. A simulation generates answers, faults and times from
/// a seed, and runs under [tokio's paused clock](https://docs.rs/tokio/latest/tokio/time/fn.pause.html), which measures the intervals
/// between attempts.
pub trait Outside: Send + Sync + 'static {
    /// Sends a request to an account, and returns the response.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no response. The request is then sent again.
    fn send(
        &self,
        request: http::Request<Body>,
    ) -> impl Future<Output = io::Result<http::Response<Body>>> + Send;

    /// Returns the time.
    fn now(&self) -> Timestamp;

    /// Returns the seed of the random numbers with which a web request is answered.
    fn seed(&self) -> [u8; 32];
}

/// The time that a service has for the beginning of its response, and for each part of it. It has a
/// second more for each MiB of the request.
const LIMIT: Duration = Duration::from_secs(60);

/// An account of an app.
pub(crate) struct Account {
    pub(crate) origin: Uri,
    pub(crate) authorization: HeaderValue,
}

/// The time after which another host than the publisher of a request performs it.
const DELAY: Duration = Duration::from_secs(100);

/// Performs the requests of an app.
///
/// The host that has published a request sends it at once. Every other host that runs the app
/// sends it if there is no answer after [`DELAY`], so a request can be sent twice.
pub(crate) async fn perform<L: Log + 'static, O: Outside>(
    log: &Arc<L>,
    outside: &Arc<O>,
    app: &AppName,
    host: &HostName,
    accounts: &Arc<BTreeMap<String, Account>>,
) {
    let prefix = Request::key(app);
    let mut performed = BTreeMap::<Key, AbortOnDropHandle<()>>::new();
    let mut after = None;
    loop {
        let page = log.read(slice::from_ref(&prefix), after).await;
        after = Some(page.position);
        for event in page.events {
            // A later event replaces the request, or removes it.
            performed.remove(&event.key);
            if event.value.is_some() {
                let is_own =
                    matches!(&event.author, Author::App(_, publisher) if publisher == host);
                let delay = if is_own { Duration::ZERO } else { DELAY };
                let (key, log, outside) = (event.key.clone(), log.clone(), outside.clone());
                let task = attempt(log, outside, accounts.clone(), event, delay);
                performed.insert(key, AbortOnDropHandle::new(tokio::spawn(task)));
            }
        }
    }
}

/// Sends a request until it is answered, and publishes the answer.
async fn attempt<L: Log + 'static, O: Outside>(
    log: Arc<L>,
    outside: Arc<O>,
    accounts: Arc<BTreeMap<String, Account>>,
    event: Event,
    delay: Duration,
) {
    let id = event.key.id();
    let account = id.split('/').nth(1).and_then(|name| accounts.get(name));
    let (Ok(Some(request)), Some(account)) = (event.decode::<Request>(), account) else { return };
    let Ok(request) = to_http(&request, account, &event) else { return };
    sleep(delay).await;
    let mut interval = Duration::from_secs(1);
    let answer = loop {
        match send(&log, &*outside, request.clone()).await {
            Ok(answer) => break answer,
            Err(_) => sleep(interval).await,
        }
        interval = (2 * interval).min(Duration::from_secs(100));
    };
    let mut batch = Batch::after(event.position);
    batch.publish(&id, Some(&answer));
    batch.publish::<Request>(&id, None);
    // On a conflict, the request has been answered, replaced or withdrawn.
    if let Err(error @ AppendError::TooLarge(_)) = log.append(batch).await {
        tracing::error!("the answer to `{id}` can't be appended: {error}");
    }
}

/// Sends a request once, and stores the body of the response. A temporary failure is an error.
async fn send<L: Log + 'static>(
    log: &Arc<L>,
    outside: &impl Outside,
    request: http::Request<Blob>,
) -> io::Result<Answer> {
    let limit = LIMIT + Duration::from_secs(request.body().size >> 20);
    let contents = |blob: Blob| blob::load(log.clone(), blob.digest, 0).map_ok(Frame::data);
    let request = request.map(|blob| Body::new(StreamBody::new(contents(blob))));
    let (head, body) = timeout(limit, outside.send(request)).await??.into_parts();
    if is_temporary(head.status) {
        return Err(io::Error::other(head.status.to_string()));
    }
    let parts = try_unfold(body, async |mut body| {
        let Some(part) = timeout(LIMIT, body.frame()).await? else { return Ok(None) };
        Ok::<_, io::Error>(Some((part?.into_data().unwrap_or_default(), body)))
    });
    let body = blob::store(&**log, parts).await?;
    let text = |value: &HeaderValue| String::from_utf8_lossy(value.as_bytes()).into_owned();
    let headers = head.headers.iter().map(|(name, value)| (name.to_string(), text(value)));
    Ok(Answer { status: head.status.as_u16(), headers: headers.collect(), body })
}

fn is_temporary(status: StatusCode) -> bool {
    status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429)
}

/// Returns the request of an event, with the origin and the credential of its account.
fn to_http(request: &Request, account: &Account, event: &Event) -> Result<http::Request<Blob>> {
    let (mut head, body) = check(request)?.into_parts();
    let mut uri = account.origin.clone().into_parts();
    uri.path_and_query = head.uri.into_parts().path_and_query;
    head.uri = Uri::from_parts(uri)?;
    let key = blake3::hash(format!("{}@{}@{}", event.key, event.position, event.time).as_bytes())
        .to_hex();
    head.headers.remove(header::HOST);
    head.headers.insert(header::AUTHORIZATION, account.authorization.clone());
    head.headers.insert("idempotency-key", HeaderValue::from_str(&key)?);
    head.headers.insert(header::CONTENT_LENGTH, body.size.into());
    Ok(http::Request::from_parts(head, body))
}

/// Returns the request without an origin, or an error if it is not valid HTTP.
pub(crate) fn check(request: &Request) -> Result<http::Request<Blob>> {
    // Another beginning could change the host of the URL.
    ensure!(request.path.starts_with('/'), "the path `{}` does not start with `/`", request.path);
    let mut http = http::Request::builder()
        .method(request.method.as_str())
        .uri(PathAndQuery::try_from(request.path.as_str())?);
    for (name, value) in &request.headers {
        http = http.header(name, value);
    }
    Ok(http.body(request.body)?)
}
