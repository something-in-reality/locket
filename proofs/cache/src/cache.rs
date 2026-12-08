//! A binary cache on loopback HTTP/1.1, its narinfos and NARs in memory, its requests recorded.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Response, StatusCode, Version};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// The body of `nix-cache-info`: the store directory the cache's paths belong to, and that nix
/// may ask it about many paths at once.
pub const CACHE_INFO: &str = "StoreDir: /nix/store\nWantMassQuery: 1\n";

/// The headers a request is recorded with.
const RECORDED: [&str; 8] = [
    "accept",
    "accept-encoding",
    "content-encoding",
    "content-length",
    "content-type",
    "expect",
    "range",
    "transfer-encoding",
];

/// A binary cache on `127.0.0.1`, served until it is dropped.
#[derive(Debug)]
pub struct Cache {
    address: SocketAddr,
    contents: Arc<Mutex<Contents>>,
    server: JoinHandle<()>,
}

/// One request nix made, and the status it was answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Its method.
    pub method: Method,
    /// Its path and query.
    pub target: String,
    /// Its HTTP version.
    pub version: Version,
    /// The headers of [`RECORDED`] it carried, by name.
    pub headers: BTreeMap<String, String>,
    /// The size of its body in bytes.
    pub body: usize,
    /// The status it was answered with.
    pub status: StatusCode,
    /// The size of the body it was answered with, in bytes; none is sent to `HEAD`.
    pub answered: usize,
}

/// What the cache holds, and what it was asked.
#[derive(Debug, Default)]
struct Contents {
    /// Narinfos by store path hash, as the text nix sent.
    narinfos: BTreeMap<String, String>,
    /// NARs by file name, as the bytes nix sent.
    nars: BTreeMap<String, Bytes>,
    /// Every request, in the order each was answered.
    requests: Vec<Request>,
}

/// What a request names.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Resource {
    /// `nix-cache-info`.
    CacheInfo,
    /// `<hash>.narinfo`.
    Narinfo(String),
    /// `nar/<file name>`.
    Nar(String),
    /// Anything else.
    Other,
}

/// A response's status, its body, and the body's media type.
#[derive(Debug)]
struct Answer {
    status: StatusCode,
    body: Bytes,
    media: Option<&'static str>,
}

impl Cache {
    /// Starts a cache on a free port of `127.0.0.1`.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the port.
    pub async fn start() -> std::io::Result<Cache> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let contents = Arc::default();
        let server = tokio::spawn(serve(listener, Arc::clone(&contents)));
        Ok(Cache {
            address,
            contents,
            server,
        })
    }

    /// Returns the cache's URL: `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Returns every request so far, and forgets them.
    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.lock().requests)
    }

    /// Returns the narinfos by store path hash.
    pub fn narinfos(&self) -> BTreeMap<String, String> {
        self.lock().narinfos.clone()
    }

    /// Returns the NARs by file name.
    pub fn nars(&self) -> BTreeMap<String, Bytes> {
        self.lock().nars.clone()
    }

    /// Removes the NAR `file`, and returns it.
    pub fn remove_nar(&self, file: &str) -> Option<Bytes> {
        self.lock().nars.remove(file)
    }

    fn lock(&self) -> MutexGuard<'_, Contents> {
        lock(&self.contents)
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl fmt::Display for Request {
    /// Writes `<method> <target> <version> [<header>=<value>; …] <size> -> <status> <size>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {:?} [", self.method, self.target, self.version)?;
        for (at, (name, value)) in self.headers.iter().enumerate() {
            let separator = if at == 0 { "" } else { "; " };
            write!(f, "{separator}{name}={value}")?;
        }
        write!(
            f,
            "] {} -> {} {}",
            self.body,
            self.status.as_u16(),
            self.answered
        )
    }
}

impl From<&str> for Resource {
    /// Reads what a request's path names.
    fn from(path: &str) -> Resource {
        let path = path.strip_prefix('/').unwrap_or(path);
        let named = |name: &&str| !name.is_empty() && !name.contains('/');
        if path == "nix-cache-info" {
            Resource::CacheInfo
        } else if let Some(hash) = path.strip_suffix(".narinfo").filter(named) {
            Resource::Narinfo(hash.into())
        } else if let Some(file) = path.strip_prefix("nar/").filter(named) {
            Resource::Nar(file.into())
        } else {
            Resource::Other
        }
    }
}

impl Contents {
    /// Answers `method` of `resource`, keeping a narinfo or a NAR that is put.
    fn answer(&mut self, method: &Method, resource: Resource, body: Bytes) -> Answer {
        let found = |body: Option<Bytes>, media| match body {
            Some(body) => Answer::new(StatusCode::OK, body, Some(media)),
            None => Answer::new(StatusCode::NOT_FOUND, Bytes::new(), None),
        };
        match (method, resource) {
            (&Method::GET | &Method::HEAD, Resource::CacheInfo) => found(
                Some(Bytes::from_static(CACHE_INFO.as_bytes())),
                "text/x-nix-cache-info",
            ),
            (&Method::GET | &Method::HEAD, Resource::Narinfo(hash)) => found(
                self.narinfos.get(&hash).cloned().map(Bytes::from),
                "text/x-nix-narinfo",
            ),
            (&Method::GET | &Method::HEAD, Resource::Nar(file)) => {
                found(self.nars.get(&file).cloned(), "application/x-nix-nar")
            }
            (&Method::GET | &Method::HEAD, Resource::Other) => found(None, ""),
            (&Method::PUT, Resource::Narinfo(hash)) => match String::from_utf8(body.into()) {
                Ok(text) => {
                    self.narinfos.insert(hash, text);
                    Answer::new(StatusCode::OK, Bytes::new(), None)
                }
                Err(_) => Answer::new(StatusCode::BAD_REQUEST, Bytes::new(), None),
            },
            (&Method::PUT, Resource::Nar(file)) => {
                self.nars.insert(file, body);
                Answer::new(StatusCode::OK, Bytes::new(), None)
            }
            _ => Answer::new(StatusCode::METHOD_NOT_ALLOWED, Bytes::new(), None),
        }
    }
}

impl Answer {
    fn new(status: StatusCode, body: Bytes, media: Option<&'static str>) -> Answer {
        Answer {
            status,
            body,
            media,
        }
    }

    fn response(self) -> Response<Full<Bytes>> {
        let mut response = Response::new(Full::new(self.body));
        *response.status_mut() = self.status;
        if let Some(media) = self.media {
            response
                .headers_mut()
                .insert(CONTENT_TYPE, hyper::header::HeaderValue::from_static(media));
        }
        response
    }
}

/// Serves each connection `listener` accepts until the task is aborted.
async fn serve(listener: TcpListener, contents: Arc<Mutex<Contents>>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let contents = Arc::clone(&contents);
        tokio::spawn(async move {
            let service = service_fn(move |request| handle(Arc::clone(&contents), request));
            // A connection that fails ends alone: each of its requests is recorded as answered.
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

/// Answers one request, and records it.
async fn handle(
    contents: Arc<Mutex<Contents>>,
    request: hyper::Request<Incoming>,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
    let method = request.method().clone();
    let target = request
        .uri()
        .path_and_query()
        .map_or_else(|| request.uri().path().to_owned(), ToString::to_string);
    let resource = Resource::from(request.uri().path());
    let version = request.version();
    let headers = RECORDED
        .iter()
        .filter_map(|name| {
            let value = request.headers().get(*name)?.to_str().ok()?;
            Some(((*name).to_owned(), value.to_owned()))
        })
        .collect();
    let body = request.into_body().collect().await?.to_bytes();
    let size = body.len();
    let mut contents = lock(&contents);
    let answer = contents.answer(&method, resource, body);
    let answered = if method == Method::HEAD {
        0
    } else {
        answer.body.len()
    };
    contents.requests.push(Request {
        method,
        target,
        version,
        headers,
        body: size,
        status: answer.status,
        answered,
    });
    Ok(answer.response())
}

/// Locks `contents`; no section holding it panics, so a poisoned lock holds whole contents.
fn lock(contents: &Mutex<Contents>) -> MutexGuard<'_, Contents> {
    contents.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_the_cache_info_a_narinfo_by_hash_a_nar_by_file_name_or_nothing() {
        assert_eq!(Resource::from("/nix-cache-info"), Resource::CacheInfo);
        assert_eq!(
            Resource::from("/abc.narinfo"),
            Resource::Narinfo("abc".into())
        );
        assert_eq!(
            Resource::from("/nar/abc.nar.xz"),
            Resource::Nar("abc.nar.xz".into())
        );
        for other in [
            "/",
            "/.narinfo",
            "/nar/",
            "/nar/a/b",
            "/log/abc.drv",
            "/abc.ls",
        ] {
            assert_eq!(Resource::from(other), Resource::Other, "{other}");
        }
    }
}
