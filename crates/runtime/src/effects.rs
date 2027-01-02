use std::{
    collections::{BTreeMap, BTreeSet},
    io, slice,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use futures::{TryStreamExt as _, stream::try_unfold};
use http::{HeaderValue, StatusCode, Uri, header, uri::PathAndQuery};
use http_body::Frame;
use http_body_util::{BodyExt as _, StreamBody, combinators::UnsyncBoxBody};
use jiff::Timestamp;
use locket_core::{
    Answer, AppName, AppendError, Author, Batch, Blob, Command, Event, HostName, Key, Log, Output,
    Record, Request,
};
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::{Result, ensure};

use crate::{Runtime, blob};

/// The contents of a request or a response, which are read while they are transferred.
pub type Body = UnsyncBoxBody<Bytes, io::Error>;

/// The network, the programs, the clock and the randomness that apps use.
///
/// `locket host` implements it with the network. The clock and the randomness are those of this machine.
/// A simulation replaces them, generates answers, faults and times from a seed, and runs under [tokio's paused clock](https://docs.rs/tokio/latest/tokio/time/fn.pause.html), which measures the intervals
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

    /// Runs a program of this host as root, and returns at least the first [`KEPT`] bytes of each of
    /// its outputs, if it prints as much.
    ///
    /// Dropping the future ends the program.
    fn run(&self, command: Command) -> impl Future<Output = Output> + Send;

    /// Returns the time.
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    /// Returns the seed of the random numbers with which a web request is answered.
    fn seed(&self) -> [u8; 32] {
        rand::random()
    }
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

/// The number of bytes that an outcome keeps of the headers of a response, and of each output of a
/// program. Twice as much is less than the largest value of the log.
pub const KEPT: usize = 500_000;

/// Performs each effect, which is a current event of the type `E` below `prefix`, and publishes the
/// outcome in place of it.
///
/// `act` returns the future of the outcome, or `None` if this host does not perform the effect. The
/// future is dropped when a later event replaces or removes the effect. An effect without an outcome
/// is performed again after a restart.
async fn perform<L: Log + 'static, E: Record, O: Record + Send, F>(
    log: &Arc<L>,
    prefix: Key,
    act: impl Fn(&Event, &E) -> Option<F>,
) where
    F: Future<Output = O> + Send + 'static,
{
    let mut performed = BTreeMap::<Key, AbortOnDropHandle<()>>::new();
    let mut after = None;
    loop {
        let page = log.read(slice::from_ref(&prefix), after).await;
        after = Some(page.position);
        for event in page.events {
            performed.remove(&event.key);
            let effect = event.decode::<E>().ok().flatten();
            let Some(outcome) = effect.and_then(|effect| act(&event, &effect)) else { continue };
            let (key, log) = (event.key.clone(), log.clone());
            let task = async move {
                let outcome = outcome.await;
                loop {
                    let page = log.read(slice::from_ref(&event.key), None).await;
                    // The effect has an outcome, or is replaced or withdrawn.
                    if page.events.iter().all(|it| it.position != event.position) {
                        return;
                    }
                    let mut batch = Batch::after(page.position);
                    batch.publish(event.key.id(), Some(&outcome));
                    batch.publish::<E>(event.key.id(), None);
                    match log.append(batch).await {
                        Ok(_) => return,
                        Err(AppendError::Conflict) => {}
                        Err(error) => {
                            return tracing::error!("no outcome of `{}`: {error}", event.key);
                        }
                    }
                }
            };
            performed.insert(key, AbortOnDropHandle::new(tokio::spawn(task)));
        }
    }
}

// r[effect.sender]
/// Performs the requests of an app.
///
/// The host that has published a request sends it at once. Every other host that runs the app
/// sends it if there is no answer after [`DELAY`], so a request can be sent twice.
pub(crate) async fn requests<L: Log + 'static, O: Outside>(
    Runtime { host, durable: log, outside, .. }: &Runtime<L, O>,
    app: &AppName,
    accounts: &BTreeMap<String, Account>,
) {
    perform(log, Request::key(app), |event, request| {
        let account = accounts.get(event.key.id().split('/').nth(1)?)?;
        let request = to_http(request, account, event).ok()?;
        let is_own = matches!(&event.author, Author::App(_, publisher) if publisher == host);
        let delay = if is_own { Duration::ZERO } else { DELAY };
        Some(answer(log.clone(), outside.clone(), request, delay))
    })
    .await;
}

// r[effect.root]
/// Runs the commands of an app for this host, which the configuration permits to the app on `hosts`.
pub(crate) async fn commands<L: Log + 'static, O: Outside>(
    Runtime { host, durable: log, outside, .. }: &Runtime<L, O>,
    app: &AppName,
    hosts: &BTreeSet<HostName>,
) {
    let prefix = Command::key(format_args!("{app}/{host}"));
    perform(log, prefix, |event, command: &Command| {
        let Author::App(call, publisher) = &event.author else { return None };
        let is_permitted = call.app == *app && hosts.contains(publisher);
        let (outside, command) = (outside.clone(), command.clone());
        is_permitted.then_some(async move {
            let mut output = outside.run(command).await;
            // r[effect.size]
            output.stdout.truncate(KEPT);
            output.stderr.truncate(KEPT);
            output
        })
    })
    .await;
}

// r[effect.retry]
/// Sends a request until it is answered.
async fn answer<L: Log + 'static>(
    log: Arc<L>,
    outside: Arc<impl Outside>,
    request: http::Request<Blob>,
    delay: Duration,
) -> Answer {
    sleep(delay).await;
    let mut interval = Duration::from_secs(1);
    loop {
        match send(&log, &*outside, request.clone()).await {
            Ok(answer) => return answer,
            Err(_) => sleep(interval).await,
        }
        interval = (2 * interval).min(Duration::from_secs(100));
    }
}

/// Sends a request once, and stores the body of the response. A temporary failure is an error.
async fn send<L: Log + 'static>(
    log: &Arc<L>,
    outside: &impl Outside,
    request: http::Request<Blob>,
) -> io::Result<Answer> {
    let limit = LIMIT + Duration::from_secs(request.body().size >> 20);
    let contents = |blob: Blob| {
        blob::load(log.clone(), blob.digest, 0)
            .inspect_err(|error| tracing::error!("the body of a request can't be read: {error}"))
            .map_ok(Frame::data)
    };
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
    // r[effect.size]
    let mut size = 0;
    let headers = headers.take_while(|(name, value)| {
        size += name.len() + value.len() + 10;
        size <= KEPT
    });
    let headers = headers.collect();
    Ok(Answer { status: head.status.as_u16(), headers, body })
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
