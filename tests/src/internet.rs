//! [`Internet`]: DNS, the vendors' APIs and the ACME directory, as a kernel reaches them in a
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

/// The address each name a stand-in answers resolves to where a test states none: one of
/// TEST-NET-1 (RFC 5737), which is no local address.
pub const STANDING: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

/// The stand-ins of what a kernel reaches on the internet.
#[derive(Debug)]
pub(crate) struct Vendors {
    pub(crate) dns: Mutex<Dns>,
    pub(crate) cloudflare: Mutex<Cloudflare>,
    pub(crate) google: Mutex<Google>,
    pub(crate) github: Mutex<Github>,
    pub(crate) acme: Arc<Directory>,
}

/// The stand-in of DNS, and of the connections a kernel makes: the addresses a name resolves to,
/// and each address a request was sent to.
#[derive(Debug, Default)]
pub struct Dns {
    /// The addresses each name a test states resolves to. A name it does not state resolves to
    /// [`STANDING`] where a stand-in answers it, and to nothing otherwise.
    pub names: BTreeMap<String, Vec<IpAddr>>,
    /// Each request a kernel sent, in order: its host, and the address it was sent to.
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

/// The stand-in that answers a host.
enum Vendor {
    Acme,
    Cloudflare,
    Github,
    Google,
}

impl Vendor {
    /// Returns the stand-in that answers `host`, where one does.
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

/// What a kernel resolves names and sends requests through: the stand-in of DNS, and the
/// stand-in of a request's host, refused where there is none. An instance Google's stand-in
/// makes joins its host, as the machine boots.
#[derive(Clone)]
pub(crate) struct Internet {
    pub(crate) vendors: Arc<Vendors>,
    pub(crate) hosts: Weak<Hosts>,
}

impl Internet {
    /// Answers `request` as the stand-in of its host does.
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
