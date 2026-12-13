//! [`Internet`]: DNS, the vendors' APIs and the ACME directory, as a kernel sees them in a
//! simulation.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Weak};

use bytes::Bytes;
use futures::future::BoxFuture;
use http_body_util::{BodyExt as _, Full};
use kernel::{HttpRequest, HttpResponse, Io};
use parking_lot::Mutex;
use schema::Name;
use wasmtime_wasi::HostWallClock as _;
use wasmtime_wasi_http::{Error, RequestOptions};

use crate::acme::{ACME, Directory};
use crate::hosts::Hosts;
use crate::vendors::{Cloudflare, Github, Google};

/// The address that a name served by a stand-in resolves to if the test configures none. It is in
/// TEST-NET-1 (RFC 5737) and is not a local address.
pub const STANDING: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

/// The stand-ins for the services a kernel connects to on the internet.
#[derive(Debug)]
pub(crate) struct Vendors {
    pub(crate) dns: Mutex<Dns>,
    pub(crate) cloudflare: Mutex<Cloudflare>,
    pub(crate) google: Mutex<Google>,
    pub(crate) github: Mutex<Github>,
    pub(crate) acme: Arc<Directory>,
}

/// The stand-in for DNS and for the connections a kernel opens. It records the addresses each
/// name resolves to and the address each request was sent to.
#[derive(Debug, Default)]
pub struct Dns {
    /// The addresses of each name configured by the test. A name the test does not configure
    /// resolves to [`STANDING`] if a stand-in serves it, and to nothing otherwise.
    pub names: BTreeMap<String, Vec<IpAddr>>,
    /// Each request a kernel sent, in order, as its host and the address it was sent to.
    pub sent: Vec<(String, SocketAddr)>,
}

impl Dns {
    /// Returns the addresses `name` resolves to.
    fn resolve(&self, name: &str) -> io::Result<Vec<IpAddr>> {
        if let Some(addresses) = self.names.get(name) {
            return Ok(addresses.clone());
        }
        match Vendor::of(name) {
            Some(_) => Ok(vec![STANDING]),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("`{name}` resolves to nothing"),
            )),
        }
    }
}

/// The stand-in that serves a host.
enum Vendor {
    Acme,
    Cloudflare,
    Github,
    Google,
}

impl Vendor {
    /// Returns the stand-in that serves `host`, or `None` if no stand-in does.
    fn of(host: &str) -> Option<Vendor> {
        match host {
            ACME => Some(Vendor::Acme),
            "api.cloudflare.com" => Some(Vendor::Cloudflare),
            "api.github.com" => Some(Vendor::Github),
            host if host.ends_with(".googleapis.com") => Some(Vendor::Google),
            _ => None,
        }
    }
}

/// The network a kernel uses to resolve names and send requests. Names are resolved by the DNS
/// stand-in, and each request goes to the stand-in for its host; a request to a host with no
/// stand-in is rejected. An instance created by the Google stand-in joins its host, as the
/// machine would when it boots.
#[derive(Clone)]
pub(crate) struct Internet {
    pub(crate) vendors: Arc<Vendors>,
    pub(crate) hosts: Weak<Hosts>,
}

impl Internet {
    /// Returns the response of the stand-in for the host of `request`, or `None` if there is
    /// none.
    fn answer(&self, request: &http::Request<Bytes>) -> Option<http::Response<Bytes>> {
        let vendors = &self.vendors;
        match Vendor::of(request.uri().host()?)? {
            Vendor::Acme => Some(Arc::clone(&vendors.acme).answer(request)),
            Vendor::Cloudflare => Some(vendors.cloudflare.lock().answer(request)),
            Vendor::Github => Some(vendors.github.lock().answer(request)),
            Vendor::Google => {
                let now = self.hosts.upgrade()?.clock.now();
                let (answer, made) = {
                    let mut google = vendors.google.lock();
                    let before: Vec<String> = google.instances.keys().cloned().collect();
                    let answer = google.answer(request, now);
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
                Some(answer)
            }
        }
    }
}

impl kernel::Internet for Internet {
    fn resolve(&self, name: &str) -> BoxFuture<'static, io::Result<Vec<IpAddr>>> {
        let resolved = self.vendors.dns.lock().resolve(name);
        Box::pin(std::future::ready(resolved))
    }

    fn send(
        &self,
        address: SocketAddr,
        request: HttpRequest,
        _: Option<RequestOptions>,
    ) -> BoxFuture<'static, Result<(HttpResponse, Io), Error>> {
        let host = request.uri().host().unwrap_or_default().to_owned();
        self.vendors.dns.lock().sent.push((host, address));
        let internet = self.clone();
        Box::pin(async move {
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
            let io: Io = Box::pin(async { Ok(()) });
            Ok((response, io))
        })
    }
}
