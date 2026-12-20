//! What the component's tasks and requests share: the newest declaration, its table and the
//! tokens of this host's units, the certified keys of the hostnames this host ends TLS for, and the orderer's challenge responses.
//! Each is a static, because each component-model task has its own thread locals.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use locket::schema::declaration::Declaration;
use locket::schema::edge::Table;
use locket::schema::{Hostname, Name};

use crate::egress::Tokens;
use rustls::ServerConfig;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

/// The declaration the component serves, with this host's name.
#[derive(Debug)]
pub(crate) struct Served {
    /// This host, or `None` in the operator's kernel.
    pub(crate) host: Option<Name>,
    /// The newest declaration.
    pub(crate) declaration: Arc<Declaration>,
    /// Its table. A declaration whose table conflicts is served as an empty table: the command
    /// signs no such declaration.
    pub(crate) table: Table,
    /// The token of each unit the declaration lists for this host.
    pub(crate) tokens: Tokens,
}

impl Served {
    /// Returns whether this host is an edge of the declaration.
    pub(crate) fn edge(&self) -> bool {
        (self.host.as_ref()).is_some_and(|host| self.declaration.edges.contains(host))
    }

    /// Returns whether this host is the orderer.
    pub(crate) fn orders(&self) -> bool {
        let orderer = locket::schema::edge::orderer(&self.declaration);
        self.host.is_some() && orderer == self.host.as_ref()
    }

    /// Returns whether this host's modules serve `name`.
    pub(crate) fn serves(&self, name: &Hostname) -> bool {
        let host = self
            .host
            .as_ref()
            .and_then(|host| self.declaration.hosts.get(host));
        host.is_some_and(|host| host.serve.contains_key(name))
    }

    /// Returns whether `port` is the port of a forward of this host: a port of its loopback
    /// address that a hostname its modules serve is forwarded to.
    pub(crate) fn forwards_to(&self, port: u16) -> bool {
        let host = self
            .host
            .as_ref()
            .and_then(|host| self.declaration.hosts.get(host));
        let forwards = host.into_iter().flat_map(|host| host.serve.values());
        forwards
            .flat_map(BTreeMap::values)
            .any(|forward| forward.port == port)
    }
}

/// The declaration served.
static SERVED: Mutex<Option<Arc<Served>>> = Mutex::new(None);

/// The certified key of each hostname this host ends TLS for.
static CERTIFIED: Mutex<BTreeMap<Hostname, Arc<CertifiedKey>>> = Mutex::new(BTreeMap::new());

/// On the orderer, the TLS-ALPN-01 response of each hostname whose order is in progress.
static CHALLENGES: Mutex<BTreeMap<Hostname, Arc<CertifiedKey>>> = Mutex::new(BTreeMap::new());

/// Returns the declaration served, or `None` before the first one.
pub(crate) fn served() -> Option<Arc<Served>> {
    SERVED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Serves `served` from now on.
pub(crate) fn serve(served: Served) {
    *SERVED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(served));
}

/// Replaces the certified keys with `certified`.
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

/// Returns the configuration of a TLS server that answers with the certified key `resolver`
/// chooses, negotiates `protocols` by ALPN, and asks for no client certificate.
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

/// Chooses the certified key of a ClientHello's server name, among the hostnames this host ends
/// TLS for.
#[derive(Debug)]
pub(crate) struct Certified;

impl ResolvesServerCert for Certified {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        named(&CERTIFIED, &hello)
    }
}

/// Chooses the TLS-ALPN-01 response of a ClientHello's server name, among the orders in progress.
#[derive(Debug)]
pub(crate) struct Challenges;

impl ResolvesServerCert for Challenges {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        named(&CHALLENGES, &hello)
    }
}
