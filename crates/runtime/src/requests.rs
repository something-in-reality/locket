use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderValue, StatusCode, Uri, header, uri::PathAndQuery};
use jiff::Timestamp;
use locket_core::{Answer, AppName, Batch, Connected, Event, HostName, Key, Log, Request};
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::{Result, ensure};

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
        request: http::Request<Bytes>,
    ) -> impl Future<Output = io::Result<http::Response<Bytes>>> + Send;

    /// Returns the time at which a web request is answered.
    fn now(&self) -> Timestamp;

    /// Returns the seed of the random numbers with which a web request is answered.
    fn seed(&self) -> [u8; 32];
}

/// The time that a service has for its response.
const LIMIT: Duration = Duration::from_secs(60);

/// An account of an app.
pub(crate) struct Account {
    pub(crate) origin: Uri,
    pub(crate) authorization: HeaderValue,
}

/// Performs the requests of an app while this host is the first of `hosts` that is connected.
pub(crate) async fn perform<L: Log + 'static, O: Outside>(
    log: &Arc<L>,
    outside: &Arc<O>,
    app: &AppName,
    host: &HostName,
    hosts: &BTreeSet<HostName>,
    accounts: &Arc<BTreeMap<String, Account>>,
) {
    let prefixes = [Key::of::<Request>(app), Key::of::<Connected>("")];
    let mut current = BTreeMap::<Key, Event>::new();
    let mut performed = BTreeMap::<Key, (Event, AbortOnDropHandle<()>)>::new();
    let mut after = None;
    loop {
        let page = log.read(&prefixes, after).await;
        after = Some(page.position);
        current.extend(page.events.into_iter().map(|event| (event.key.clone(), event)));
        current.retain(|_, event| event.value.is_some());
        let connected = |host: &&HostName| current.contains_key(&Key::of::<Connected>(host));
        let first = hosts.iter().find(connected) == Some(host);
        let requests = current.iter().filter(|(key, _)| first && key.starts_with(&prefixes[0]));
        performed = requests
            .map(|(key, event)| {
                let running = performed.remove(key).filter(|(of, _)| of == event);
                let start = || {
                    let task =
                        attempt(log.clone(), outside.clone(), accounts.clone(), event.clone());
                    (event.clone(), AbortOnDropHandle::new(tokio::spawn(task)))
                };
                (key.clone(), running.unwrap_or_else(start))
            })
            .collect();
    }
}

/// Sends a request until it is answered, and publishes the answer.
async fn attempt<L: Log, O: Outside>(
    log: Arc<L>,
    outside: Arc<O>,
    accounts: Arc<BTreeMap<String, Account>>,
    event: Event,
) {
    let id = event.key.id();
    let account = id.split('/').nth(1).and_then(|name| accounts.get(name));
    let (Ok(Some(request)), Some(account)) = (event.decode::<Request>(), account) else { return };
    let Ok(request) = to_http(&request, account, &event) else { return };
    let mut interval = Duration::from_secs(1);
    let response = loop {
        match timeout(LIMIT, outside.send(request.clone())).await {
            Ok(Ok(response)) if !is_temporary(response.status()) => break response,
            _ => sleep(interval).await,
        }
        interval = (2 * interval).min(Duration::from_secs(100));
    };
    let (head, body) = response.into_parts();
    let text = |value: &HeaderValue| String::from_utf8_lossy(value.as_bytes()).into_owned();
    let headers = head.headers.iter().map(|(name, value)| (name.to_string(), text(value)));
    let answer =
        Answer { status: head.status.as_u16(), headers: headers.collect(), body: body.into() };
    let mut batch = Batch::after(event.position);
    batch.publish(id, Some(&answer));
    batch.publish::<Request>(id, None);
    // On a conflict, the request has been answered, replaced or withdrawn.
    let _ = log.append(batch).await;
}

fn is_temporary(status: StatusCode) -> bool {
    status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429)
}

/// Returns the request of an event, with the origin and the credential of its account.
fn to_http(request: &Request, account: &Account, event: &Event) -> Result<http::Request<Bytes>> {
    let (mut head, body) = check(request)?.into_parts();
    let mut uri = account.origin.clone().into_parts();
    uri.path_and_query = head.uri.into_parts().path_and_query;
    head.uri = Uri::from_parts(uri)?;
    let key = blake3::hash(format!("{}@{}", event.key, event.position).as_bytes()).to_hex();
    head.headers.remove(header::HOST);
    head.headers.insert(header::AUTHORIZATION, account.authorization.clone());
    head.headers.insert("idempotency-key", HeaderValue::from_str(&key)?);
    Ok(http::Request::from_parts(head, body))
}

/// Returns the request without an origin, or an error if it is not valid HTTP.
pub(crate) fn check(request: &Request) -> Result<http::Request<Bytes>> {
    // Another beginning could change the host of the URL.
    ensure!(request.path.starts_with('/'), "the path `{}` does not start with `/`", request.path);
    let mut http = http::Request::builder()
        .method(request.method.as_str())
        .uri(PathAndQuery::try_from(request.path.as_str())?);
    for (name, value) in &request.headers {
        http = http.header(name, value);
    }
    Ok(http.body(Bytes::from(request.body.clone()))?)
}
