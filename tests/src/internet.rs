//! [`Internet`]: the vendors' APIs and the ACME directory, as a component's `wasi:http/client`
//! reaches them in a simulation.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use schema::Name;
use wasmtime_wasi_http::{Error, RequestOptions, WasiBody, WasiHttpHooks};

use crate::acme::{ACME, Directory};
use crate::hosts::Hosts;
use crate::vendors::{Cloudflare, Github, Google};

/// The stand-ins of what a component's `wasi:http/client` reaches.
#[derive(Debug)]
pub(crate) struct Vendors {
    pub(crate) cloudflare: Mutex<Cloudflare>,
    pub(crate) google: Mutex<Google>,
    pub(crate) github: Mutex<Github>,
    pub(crate) acme: Arc<Directory>,
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The hooks a kernel sends a component's request through: to the stand-in of the request's
/// host, and refused where there is none. An instance Google's stand-in makes joins its host, as
/// the machine boots.
#[derive(Clone)]
pub(crate) struct Internet {
    pub(crate) vendors: Arc<Vendors>,
    pub(crate) hosts: Weak<Hosts>,
}

impl Internet {
    /// Answers `request` as the stand-in of its host does.
    fn answer(&self, request: &http::Request<Bytes>) -> Option<http::Response<Bytes>> {
        let host = request.uri().host()?;
        let vendors = &self.vendors;
        if host == ACME {
            return Some(Arc::clone(&vendors.acme).answer(request));
        }
        if host == "api.cloudflare.com" {
            return Some(lock(&vendors.cloudflare).answer(request));
        }
        if host == "api.github.com" {
            return Some(lock(&vendors.github).answer(request));
        }
        if host.ends_with(".googleapis.com") {
            let (answer, made) = {
                let mut google = lock(&vendors.google);
                let before: Vec<String> = google.instances.keys().cloned().collect();
                let answer = google.answer(request);
                let made: Vec<String> = (google.instances.keys())
                    .filter(|instance| !before.contains(instance))
                    .cloned()
                    .collect();
                (answer, made)
            };
            if let Some(hosts) = self.hosts.upgrade() {
                let prefix = format!("{}-", hosts.locket);
                let joined = made
                    .iter()
                    .filter_map(|instance| instance.strip_prefix(&prefix));
                for host in joined.filter_map(|host| host.parse::<Name>().ok()) {
                    let hosts = Arc::clone(&hosts);
                    tokio::spawn(async move { hosts.join(&host).await });
                }
            }
            return Some(answer);
        }
        None
    }
}

impl WasiHttpHooks for Internet {
    fn send_request(
        &mut self,
        request: http::Request<WasiBody>,
        _: Option<RequestOptions>,
        _: Box<dyn Future<Output = Result<(), Error>> + Send>,
    ) -> Box<
        dyn Future<
                Output = Result<
                    (
                        http::Response<WasiBody>,
                        Box<dyn Future<Output = Result<(), Error>> + Send>,
                    ),
                    Error,
                >,
            > + Send,
    > {
        let internet = self.clone();
        Box::new(async move {
            let (parts, body) = request.into_parts();
            let body = body.collect().await?.to_bytes();
            let request = http::Request::from_parts(parts, body);
            let response = internet
                .answer(&request)
                .ok_or(Error::DestinationNotFound)?;
            let response = response.map(|body| {
                Full::new(body)
                    .map_err(|never| match never {})
                    .boxed_unsync()
            });
            let io: Box<dyn Future<Output = Result<(), Error>> + Send> = Box::new(async { Ok(()) });
            Ok((response, io))
        })
    }
}
