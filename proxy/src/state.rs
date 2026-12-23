//! What the component's tasks and requests share. Each is a static, because each component-model task has
//! its own thread locals.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use locket::schema::declaration::Declaration;
use locket::schema::proxy::Table;
use locket::schema::{Hostname, Name};

use rustls::ServerConfig;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

#[derive(Debug)]
pub(crate) struct Served {
    pub(crate) host: Name,
    pub(crate) declaration: Arc<Declaration>,
    /// Empty if the table of the declaration conflicts, though the command signs no such declaration.
    pub(crate) table: Table,
}

impl Served {
    pub(crate) fn proxy(&self) -> bool {
        self.declaration.proxy.as_ref() == Some(&self.host)
    }

    /// Returns whether this host's modules serve `name`.
    pub(crate) fn serves(&self, name: &Hostname) -> bool {
        let host = self.declaration.hosts.get(&self.host);
        host.is_some_and(|host| host.serve.contains_key(name))
    }

    /// Returns whether a hostname that this host's modules serve is forwarded to `port` of its loopback
    /// address.
    pub(crate) fn forwards_to(&self, port: u16) -> bool {
        let host = self.declaration.hosts.get(&self.host);
        let forwards = host.into_iter().flat_map(|host| host.serve.values());
        forwards
            .flat_map(BTreeMap::values)
            .any(|forward| forward.port == port)
    }
}

static SERVED: Mutex<Option<Arc<Served>>> = Mutex::new(None);

/// The certified key of each hostname this host ends TLS for.
static CERTIFIED: Mutex<BTreeMap<Hostname, Arc<CertifiedKey>>> = Mutex::new(BTreeMap::new());

/// On the proxy, the TLS-ALPN-01 response of each hostname whose order is in progress.
static CHALLENGES: Mutex<BTreeMap<Hostname, Arc<CertifiedKey>>> = Mutex::new(BTreeMap::new());

pub(crate) fn served() -> Option<Arc<Served>> {
    SERVED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

pub(crate) fn serve(served: Arc<Served>) {
    *SERVED.lock().unwrap_or_else(PoisonError::into_inner) = Some(served);
}

pub(crate) fn certify(certified: BTreeMap<Hostname, Arc<CertifiedKey>>) {
    *CERTIFIED.lock().unwrap_or_else(PoisonError::into_inner) = certified;
}

/// Sets the TLS-ALPN-01 response for `name`, or removes it if `response` is `None`.
pub(crate) fn challenge(name: &Hostname, response: Option<Arc<CertifiedKey>>) {
    let mut challenges = CHALLENGES.lock().unwrap_or_else(PoisonError::into_inner);
    match response {
        Some(response) => challenges.insert(name.clone(), response),
        None => challenges.remove(name),
    };
}

/// Returns the entry of `map` for the server name of `hello`.
fn named(
    map: &Mutex<BTreeMap<Hostname, Arc<CertifiedKey>>>,
    hello: &ClientHello<'_>,
) -> Option<Arc<CertifiedKey>> {
    let name: Hostname = hello.server_name()?.to_ascii_lowercase().parse().ok()?;
    map.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&name)
        .cloned()
}

/// Returns the configuration of a TLS server that answers with the key that `resolver` chooses, and
/// negotiates `protocols` by ALPN.
pub(crate) fn server(
    resolver: impl ResolvesServerCert + 'static,
    protocols: Vec<Vec<u8>>,
) -> Arc<ServerConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default versions")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(resolver));
    config.alpn_protocols = protocols;
    Arc::new(config)
}

#[derive(Debug)]
pub(crate) struct Certified;

impl ResolvesServerCert for Certified {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        named(&CERTIFIED, &hello)
    }
}

#[derive(Debug)]
pub(crate) struct Challenges;

impl ResolvesServerCert for Challenges {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        named(&CHALLENGES, &hello)
    }
}
