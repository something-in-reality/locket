use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode, Uri, header, uri::PathAndQuery};
use jiff::Timestamp;
use locket_core::{Answer, AppName, Batch, Connected, Event, HostName, Key, Log, Request};
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::{Result, format_err};

/// The network, the clock and the randomness that apps use.
///
/// `locketd` implements it with the network. A simulation generates answers, faults and times from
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
    let request = match event.decode::<Request>() {
        Ok(Some(request)) => id.split('/').nth(1).and_then(|name| {
            let mut request = to_http(&request, accounts.get(name)?).ok()?;
            let key = blake3::hash(format!("{}@{}", event.key, event.position).as_bytes());
            let key = HeaderValue::from_str(&key.to_hex()).ok()?;
            request.headers_mut().insert("idempotency-key", key);
            Some(request)
        }),
        _ => None,
    };
    let Some(request) = request else { return };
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

/// Returns the request with the origin and the credential of `account`.
pub(crate) fn to_http(request: &Request, account: &Account) -> Result<http::Request<Bytes>> {
    let mut uri = account.origin.clone().into_parts();
    uri.path_and_query = Some(PathAndQuery::try_from(request.path.as_str())?);
    let mut headers = HeaderMap::new();
    for (name, value) in &request.headers {
        headers.append(http::HeaderName::try_from(name)?, HeaderValue::try_from(value)?);
    }
    headers.remove(header::HOST);
    headers.insert(header::AUTHORIZATION, account.authorization.clone());
    let mut http = http::Request::new(Bytes::from(request.body.clone()));
    *http.method_mut() = request.method.parse().map_err(|_| format_err!("invalid method"))?;
    *http.uri_mut() = Uri::from_parts(uri)?;
    *http.headers_mut() = headers;
    Ok(http)
}
