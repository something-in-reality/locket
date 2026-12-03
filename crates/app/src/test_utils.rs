//! A component loaded and requested in one process, as an app's own tests run it.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::LazyLock;

use bytes::Bytes;
use http::header::HOST;
use http_body_util::{BodyExt as _, Full};

use crate::{App, Apps, Caller, Result, World};

/// The engine of every [`Runtime`] of a process.
static APPS: LazyLock<Apps> = LazyLock::new(|| Apps::new().expect("the engine is created"));

/// A component loaded as a host loads it, answering requests from a client on loopback.
#[derive(Debug, Clone)]
pub struct Runtime {
    app: App,
}

impl Runtime {
    /// Loads the component at `path` as app `app`.
    ///
    /// # Errors
    ///
    /// [`Error::Compile`] and [`Error::Link`], as [`Apps::load`].
    pub fn load(path: impl AsRef<Path>) -> Result<Runtime> {
        let name = "app".parse().expect("`app` is a name");
        Ok(Runtime {
            app: APPS.load(name, path.as_ref())?,
        })
    }

    /// Returns what the component imports and exports.
    pub fn world(&self) -> &World {
        self.app.world()
    }

    /// Sends `request`, with `Host: localhost` unless it names a host, and returns the response
    /// with its whole body.
    ///
    /// # Errors
    ///
    /// Those of [`App::handle`], and [`Error::Body`] if the body fails.
    pub async fn send(&self, mut request: http::Request<Bytes>) -> Result<http::Response<Bytes>> {
        request
            .headers_mut()
            .entry(HOST)
            .or_insert(http::HeaderValue::from_static("localhost"));
        let caller = Caller::Client(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        let response = self.app.handle(request.map(Full::new), caller).await?;
        let (parts, body) = response.into_parts();
        let body = body.collect().await?.to_bytes();
        Ok(http::Response::from_parts(parts, body))
    }

    /// Sends `GET` of `path`.
    ///
    /// # Errors
    ///
    /// Those of [`Runtime::send`].
    pub async fn get(&self, path: &str) -> Result<http::Response<Bytes>> {
        self.send(request(http::Method::GET, path)).await
    }

    /// Sends `HEAD` of `path`.
    ///
    /// # Errors
    ///
    /// Those of [`Runtime::send`].
    pub async fn head(&self, path: &str) -> Result<http::Response<Bytes>> {
        self.send(request(http::Method::HEAD, path)).await
    }
}

/// Returns a request of `method` at `path`, with no body.
fn request(method: http::Method, path: &str) -> http::Request<Bytes> {
    http::Request::builder()
        .method(method)
        .uri(path)
        .body(Bytes::new())
        .expect("a method and a path make a request")
}
