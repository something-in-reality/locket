//! Stand-ins for what the providers call. Each is an account in memory, served over its
//! provider's API to who has its token, and is in the folder `stand_in` of its provider's.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Method, StatusCode, header};
use parking_lot::Mutex;
use schema::Name;
use serde_json::Value;

pub(crate) use failing::Refusal;
pub use failing::{Failing, Failures};

use crate::acme::{ACME, Directory};
use crate::image;
use crate::internet::{Dns, SERVICES};

mod failing;

/// Makes [`Providers`] of the module of each stand-in, by the name of its provider.
macro_rules! providers {
    ($($module:ident = $provider:literal),* $(,)?) => {
        /// The stand-ins for the services that a kernel connects to on the internet.
        #[derive(Debug)]
        pub struct Providers {
            pub dns: Mutex<Dns>,
            pub acme: Arc<Directory>,
            $(pub $module: Mutex<$module::StandIn>,)*
        }

        impl Providers {
            /// Returns the stand-ins with `acme` as the ACME directory, and empty accounts whose providers
            /// draw their failures from `seed`.
            #[must_use]
            pub fn new(seed: u64, acme: Directory) -> Providers {
                let providers = Providers {
                    dns: Mutex::default(),
                    acme: Arc::new(acme),
                    $($module: Mutex::default(),)*
                };
                for (name, provider) in providers.all() {
                    *provider.lock().failures_mut() = Failures::new(seed, name);
                }
                providers
            }

            /// Returns each stand-in by the name of its provider.
            #[must_use]
            pub fn all(&self) -> Vec<(&'static str, &Mutex<dyn Provider>)> {
                vec![$(($provider, &self.$module),)*]
            }
        }
    };
}

include!(concat!(env!("OUT_DIR"), "/providers.rs"));

/// A provider's stand-in: the account that it serves over the provider's API, the requests it records, and
/// how it fails ([`Failing`]).
pub trait Provider: Debug + Send {
    /// Returns the names that it answers at. One that begins with `*.` is each name below the rest.
    fn names(&self) -> &'static [&'static str];

    /// Returns what the provider's `token.secret` holds.
    fn token(&self) -> String;

    fn failures(&self) -> &Failures;

    fn failures_mut(&mut self) -> &mut Failures;

    fn requests(&self) -> &[(Method, String)];

    fn resources(&self) -> Vec<String>;

    fn answer(&mut self, request: &http::Request<Bytes>, now: Duration) -> http::Response<Bytes>;

    /// Returns the addresses that the account's records give `name`.
    fn resolve(&self, _name: &str) -> Vec<IpAddr> {
        Vec::new()
    }

    /// Returns each machine that the account has, and whether it runs.
    fn machines(&self) -> BTreeMap<String, bool> {
        BTreeMap::new()
    }

    /// Returns the disk that the machine `name` was made from.
    fn disk(&self, _name: &str) -> Option<Vec<u8>> {
        None
    }

    /// Returns the public address of the machine `name`, if the account has it.
    fn address(&self, _name: &str) -> Option<IpAddr> {
        None
    }

    /// Returns whether a TCP connection from the internet reaches `address`, which it does unless that
    /// is a machine's whose account refuses it.
    fn reaches(&self, _address: SocketAddr) -> bool {
        true
    }

    fn fail(&mut self, failing: Failing) {
        self.failures_mut().set(failing);
    }

    fn writes(&self) -> Vec<(Method, String)> {
        let requests = self.requests().iter();
        let writes = requests.filter(|(method, _)| method != Method::GET);
        writes.cloned().collect()
    }
}

impl Providers {
    /// Returns the names that the internet's services answer at.
    pub(crate) fn names(&self) -> Vec<&'static str> {
        let providers = self.all().into_iter();
        let names = providers.flat_map(|(_, provider)| provider.lock().names());
        names
            .copied()
            .chain(image::RELEASES)
            .chain([ACME])
            .collect()
    }

    /// Returns the provider that answers at `host`.
    pub(crate) fn at(&self, host: &str) -> Option<&Mutex<dyn Provider>> {
        let mut providers = self.all().into_iter();
        let provider = providers.find(|(_, provider)| {
            let names = provider.lock().names();
            names.iter().any(|name| names_host(name, host))
        });
        provider.map(|(_, provider)| provider)
    }

    /// Returns the addresses `name` resolves to on the internet: those configured for it
    /// ([`Dns::names`]); [`SERVICES`] for a name a stand-in serves; and otherwise the addresses of
    /// its records in the providers' accounts.
    pub fn resolve(&self, name: &str) -> io::Result<Vec<IpAddr>> {
        if let Some(addresses) = self.dns.lock().names.get(name) {
            return Ok(addresses.clone());
        }
        let served = self.names().iter().any(|served| names_host(served, name));
        let addresses: Vec<IpAddr> = match served {
            true => vec![SERVICES],
            false => {
                let providers = self.all().into_iter();
                let resolved = providers.flat_map(|(_, provider)| provider.lock().resolve(name));
                resolved.collect()
            }
        };
        if addresses.is_empty() {
            let unresolved = format!("`{name}` resolves to nothing");
            return Err(io::Error::new(io::ErrorKind::NotFound, unresolved));
        }
        Ok(addresses)
    }

    /// Returns the token of each provider that `locket` configures an account of, as its provider's
    /// `token.secret` holds it.
    #[must_use]
    pub fn tokens(&self, locket: &manifest::Locket) -> BTreeMap<Name, String> {
        let providers = self.all().into_iter();
        let providers = providers.map(|(name, provider)| (Name::from_static(name), provider));
        let configured = providers.filter(|(name, _)| {
            let accounts = locket.accounts.get(name);
            accounts.is_some_and(|accounts| !accounts.is_empty())
        });
        configured
            .map(|(name, provider)| (name, provider.lock().token()))
            .collect()
    }
}

/// Returns whether `name`, which may begin with `*.`, is that of `host`.
fn names_host(name: &str, host: &str) -> bool {
    match name.strip_prefix('*') {
        Some(below) => host.ends_with(below),
        None => name == host,
    }
}

pub(crate) fn bearer(request: &http::Request<Bytes>) -> Option<&str> {
    let authorization = request.headers().get(header::AUTHORIZATION)?;
    authorization.to_str().ok()?.strip_prefix("Bearer ")
}

pub(crate) fn answer(status: StatusCode, body: &Value) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::from(body.to_string()));
    *response.status_mut() = status;
    response
}

pub(crate) fn empty(status: StatusCode) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::new());
    *response.status_mut() = status;
    response
}

pub(crate) fn body(request: &http::Request<Bytes>) -> Value {
    serde_json::from_slice(request.body()).unwrap_or_default()
}

pub(crate) fn with(
    mut response: http::Response<Bytes>,
    name: impl header::IntoHeaderName,
    value: &str,
) -> http::Response<Bytes> {
    let value = HeaderValue::from_str(value).expect("a header's value");
    response.headers_mut().insert(name, value);
    response
}

pub(crate) fn numbered(request: &http::Request<Bytes>, name: &str) -> Option<usize> {
    let query = request.uri().query().unwrap_or_default();
    let mut pairs = url::form_urlencoded::parse(query.as_bytes());
    pairs
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.parse().ok())
}

#[cfg(test)]
pub(crate) fn request(
    method: Method,
    uri: &str,
    token: &str,
    body: &Value,
) -> http::Request<Bytes> {
    http::Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Bytes::from(body.to_string()))
        .expect("a request")
}
