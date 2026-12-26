//! HTTP: the requests to the apps of the host, and those of the apps to their accounts.

use std::{collections::BTreeMap, io, net::Ipv4Addr, sync::Arc};

use bytes::Bytes;
use http::{Request, Response, StatusCode, Uri, header::HOST};
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use jiff::Timestamp;
use locket_core::Log;
use locket_runtime::{App, Outside};
use tokio::{net::TcpListener, sync::watch};

/// The apps with a web handler, by their addresses, such as `example.org/blog`.
pub(crate) type Addresses<L, D> = BTreeMap<String, Arc<App<L, D, Internet>>>;

/// Serves the apps at port 80 of the loopback address.
pub(crate) async fn serve<L: Log + 'static, D: Log + 'static>(
    apps: watch::Receiver<Addresses<L, D>>,
) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 80)).await?;
    loop {
        let (stream, _) = listener.accept().await?;
        let apps = apps.clone();
        let service = service_fn(move |request| respond(apps.clone(), request));
        tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(stream), service));
    }
}

/// Passes a request to the app at its address.
async fn respond<L: Log + 'static, D: Log + 'static>(
    apps: watch::Receiver<Addresses<L, D>>,
    request: Request<Incoming>,
) -> hyper::Result<Response<Full<Bytes>>> {
    let (mut head, body) = request.into_parts();
    let host = head.headers.get(HOST).and_then(|host| host.to_str().ok()).unwrap_or_default();
    head.uri = format!("http://{host}{}", head.uri).parse().unwrap_or_default();
    let Some(app) = find(&apps.borrow(), &head.uri).cloned() else {
        let mut response = Response::default();
        *response.status_mut() = StatusCode::NOT_FOUND;
        return Ok(response);
    };
    let body = body.collect().await?.to_bytes();
    Ok(app.respond(Request::from_parts(head, body)).await.map(Full::new))
}

/// Returns the value of the longest address that `url` begins with, in whole segments.
fn find<'a, T>(addresses: &'a BTreeMap<String, T>, url: &Uri) -> Option<&'a T> {
    let url = format!("{}{}", url.host()?.to_ascii_lowercase(), url.path());
    let contains = |address: &str| {
        let rest = url.strip_prefix(address.trim_end_matches('/'));
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let matching = addresses.iter().filter(|(address, _)| contains(address));
    matching.max_by_key(|(address, _)| address.len()).map(|(_, value)| value)
}

/// The network, the clock and the randomness of the host.
pub(crate) struct Internet(reqwest::Client);

impl Internet {
    // r[effect.credential]
    /// Creates a client that follows no redirect, as its target could have another origin.
    pub(crate) fn new() -> reqwest::Result<Self> {
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        Ok(Self(client.build()?))
    }
}

impl Outside for Internet {
    async fn send(&self, request: Request<Bytes>) -> io::Result<Response<Bytes>> {
        let request = request.try_into().map_err(io::Error::other)?;
        let response = self.0.execute(request).await.map_err(io::Error::other)?;
        let (head, body) = Response::from(response).into_parts();
        let body = body.collect().await.map_err(io::Error::other)?;
        Ok(Response::from_parts(head, body.to_bytes()))
    }

    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn seed(&self) -> [u8; 32] {
        rand::random()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_address_in_whole_segments_answers() {
        let addresses = ["example.org", "example.org/blog", "example.org/blog/old/"];
        let addresses = addresses.map(|address| (address.to_owned(), address)).into();
        let found = |url: &str| find(&addresses, &url.parse().unwrap()).copied();

        assert_eq!(found("http://example.org/"), Some("example.org"));
        assert_eq!(found("http://EXAMPLE.org:80/blogs?page=2"), Some("example.org"));
        assert_eq!(found("http://example.org/blog?page=2"), Some("example.org/blog"));
        assert_eq!(found("http://example.org/blog/old"), Some("example.org/blog/old/"));
        assert_eq!(found("http://example.org.evil/blog"), None);
        assert_eq!(found("http://www.example.org/"), None);
    }
}
