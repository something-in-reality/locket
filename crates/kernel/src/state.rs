//! The resources an instance of a component can access: its store's [`State`], built from its
//! grants, with the context of each native component it may import, and the linker for its
//! imports.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use parking_lot::Mutex;
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use schema::declaration::{Component, Declaration, Grants, Mode, Sockets, Source};
use schema::{Name, native};
use tokio::io::AsyncWrite;
use wasmtime::component::{Accessor, HasData, Linker, ResourceTable};
use wasmtime::{ResourceLimiter, bail, format_err};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream};
use wasmtime_wasi::p3::bindings::sockets::ip_name_lookup::{self, ErrorCode as LookupError};
use wasmtime_wasi::p3::bindings::sockets::types::{self as sockets, IpAddress};
use wasmtime_wasi::sockets::{SocketAddrUse, WasiSockets, WasiSocketsView};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_config::{WasiConfig, WasiConfigVariables};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

use crate::inner::Inner;
use crate::signer::{self, Signer};
use crate::{engine, link, names, proc, web};

/// The contents of an instance's store: its WASI context, limited by its grants; the table that
/// contains its resources, including those of native components; and the context of each native
/// component it may import, limited by its grants, which determines what the native component's
/// host functions can access.
pub(crate) struct State {
    wasi: WasiCtx,
    pub(crate) table: ResourceTable,
    http: WasiHttpCtx,
    /// The hooks of `wasi:http/client`, which allow the hosts listed in the grant.
    client: web::Client,
    /// The hooks of an imported `wasi:http/handler`: the kernel, which routes by name.
    router: web::Router,
    config: WasiConfigVariables,
    /// The log available to `log`: the log as accessed by the component, which the `log` host
    /// limits to the component's grant.
    pub(crate) log: log::Log,
    /// The context of `object`: the containers listed in the grant.
    pub(crate) object: object::Context,
    /// The signer of `locket:identity`: the component's key, limited to its grant's audiences.
    pub(crate) identity: Signer,
    /// The context of `proc`: the programs listed in the grant.
    pub(crate) proc: proc::Granted,
    /// The addresses `wasi:sockets` can connect to: the addresses listed in the `connect` grant,
    /// and the addresses its names resolved to.
    connects: Connects,
    pub(crate) memory: Memory,
}

/// An error that prevents an instance's state from being created.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A directory of a `filesystem` grant cannot be opened.
    #[error("failed to open granted directory `{path}`")]
    Grant {
        path: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The component's state directory cannot be created or opened.
    #[error("failed to open the state directory")]
    State(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A sealed setting cannot be opened.
    #[error(transparent)]
    Setting(#[from] crate::setting::Error),
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("component", &self.router.component)
            .finish_non_exhaustive()
    }
}

impl State {
    /// Returns the state of the `generation`th instance of the component `name`, declared as
    /// `component` in `declaration`, on `inner`'s host.
    ///
    /// # Errors
    ///
    /// Returns an error if a grant's directory or a sealed setting cannot be opened.
    pub(crate) fn new(
        inner: &Arc<Inner>,
        declaration: &Declaration,
        name: &Name,
        component: &Component,
        generation: u64,
    ) -> Result<State, Error> {
        let grants = &component.grants;
        let mut wasi = WasiCtx::builder();
        wasi.inherit_stdout();
        wasi.stderr(Diagnostics {
            inner: Arc::downgrade(inner),
            component: name.clone(),
        });
        inner.clock.give(&mut wasi);
        // On a single-threaded runtime, each file operation runs in place, ordered with every
        // other task. On any other runtime, it runs on tokio's blocking threads, which is
        // wasmtime-wasi's default.
        wasi.allow_blocking_current_thread(crate::ordered());
        let seed = random(&inner.seed, &inner.host, name, generation);
        wasi.secure_random(StdRng::from_seed(seed));
        wasi.insecure_random(StdRng::from_seed(blake3::hash(&seed).into()));
        wasi.insecure_random_seed(u128::from_le_bytes(
            seed[..16].try_into().expect("16 bytes"),
        ));
        for (path, mode) in &grants.filesystem {
            let host = inner.directories.root.join(path.trim_start_matches('/'));
            let perms = match mode {
                Mode::Read => FsPerms::ReadOnly,
                Mode::Write => FsPerms::ReadWrite,
            };
            wasi.preopened_dir(&host, path, perms)
                .map_err(|error| Error::Grant {
                    path: path.clone(),
                    source: error.into(),
                })?;
        }
        if grants.state {
            let directory = inner.directories.state.join(name.as_str());
            std::fs::create_dir_all(&directory)
                .map_err(|error: io::Error| Error::State(error.into()))?;
            wasi.preopened_dir(&directory, "/state", FsPerms::ReadWrite)
                .map_err(|error| Error::State(error.into()))?;
        }
        let connects = Connects::new(&grants.sockets.connect, Arc::clone(&inner.internet));
        sockets(&mut wasi, grants, connects.clone(), Arc::downgrade(inner));
        let principal = inner.identity.principal(name);
        let natives = &inner.natives;
        Ok(State {
            wasi: wasi.build(),
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            client: web::Client {
                granted: grants.http.clone(),
                internet: Arc::clone(&inner.internet),
            },
            router: web::Router {
                inner: Arc::downgrade(inner),
                component: name.clone(),
            },
            config: crate::setting::variables(&inner.identity, declaration, name, component)?,
            log: natives.log.log(principal.clone()),
            object: natives.object.context(principal, grants.containers.clone()),
            identity: Signer::new(inner, name, Some(grants.audiences.clone())),
            proc: proc::Granted::new(&grants.proc, natives.proc.clone()),
            connects,
            memory: Memory {
                limit: usize::try_from(component.memory).unwrap_or(usize::MAX),
                used: 0,
            },
        })
    }

    /// Returns the [`Connects`] that `wasi:sockets/ip-name-lookup` resolves names through.
    fn connects(&mut self) -> &Connects {
        &self.connects
    }

    /// Returns the view of `wasi:http` used by a request through the imported
    /// `wasi:http/handler`.
    pub(crate) fn routed(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.router,
        }
    }

    /// Returns the view of `wasi:config`.
    fn config(&mut self) -> WasiConfig<'_> {
        WasiConfig::from(&self.config)
    }
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// `wasi:http/types` and `wasi:http/client`, whose requests use the client's hooks.
impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.client,
        }
    }
}

/// The interface through which the kernel provides each component its identity, in the form
/// [`names::is`] expects.
const IDENTITY_NAME: &str = "locket:identity/identity";

/// Returns the linker for the imports of `component`, the component `name` of `declaration` on
/// `inner`'s host. An interface that contains only types is linked as an empty instance. Every
/// other import must be in the component's world or belong to a package provided without a
/// grant. A `wasi:` interface other than `wasi:http/handler` is linked to the kernel's
/// implementation, which for `wasi:sockets/ip-name-lookup` is the kernel's own and resolves the
/// names listed in a `connect` grant. An interface exported by `log`, `object` or `proc`, or
/// `locket:identity`, is linked to that native component. Any other import is linked to its
/// route.
///
/// # Errors
///
/// Returns an error if an import is not in the component's world, no single component exports
/// it, or it cannot be defined.
pub(crate) fn linker(
    inner: &Arc<Inner>,
    declaration: &Declaration,
    name: &Name,
    component: &wasmtime::component::Component,
) -> wasmtime::Result<Linker<State>> {
    let engine = engine::engine();
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::cli::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::filesystem::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
    sockets::add_to_linker::<_, WasiSockets>(&mut linker, <State as WasiSocketsView>::sockets)?;
    ip_name_lookup::add_to_linker::<_, Lookup>(&mut linker, State::connects)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_config::add_to_linker(&mut linker, State::config)?;
    let stated = declaration
        .components
        .get(name)
        .ok_or_else(|| format_err!("no component `{name}`"))?;
    let mut natives = BTreeSet::new();
    for (import, item) in component.component_type().imports(engine) {
        if link::types_only(&item.ty, engine) {
            linker.instance(import)?;
            continue;
        }
        let listed = stated.world.imports.iter().any(|listed| listed == import);
        if !(names::ungranted(import) || listed) {
            bail!("`{import}` is not in its world");
        }
        if names::is(import, "wasi:http/handler") {
            web::add_handler_to_linker(&mut linker, import)?;
            continue;
        }
        if import.starts_with("wasi:") {
            continue;
        }
        let target = declaration
            .route(name, import)
            .ok_or_else(|| format_err!("no one component exports `{import}`"))?;
        let source = declaration
            .components
            .get(target)
            .map(|target| &target.source);
        match (source, target) {
            (Some(Source::Native), native::LOG | native::OBJECT | native::PROC) => {
                natives.insert(target);
            }
            (Some(Source::Native), native::KERNEL) if names::is(import, IDENTITY_NAME) => {
                natives.insert(target);
            }
            _ => link::link(&mut linker, component, import, inner.route(name, import))?,
        }
    }
    if natives.contains(native::LOG) {
        log::add_to_linker(&mut linker, |state: &mut State| log::View::new(&state.log))?;
    }
    if natives.contains(native::OBJECT) {
        object::add_to_linker(&mut linker, |state: &mut State| {
            object::View::new(&mut state.table, &state.object)
        })?;
    }
    if natives.contains(native::KERNEL) {
        signer::add_to_linker(&mut linker)?;
    }
    if natives.contains(native::PROC) {
        proc::add_to_linker(&mut linker)?;
    }
    Ok(linker)
}

/// Allows `wasi:sockets` to listen on the TCP ports listed in `grants`, on any address or only on
/// the loopback address, and to connect to the addresses `connects` allows. If `grants` grants
/// the hosts' `hostnames`, also allows the ports specified by the declaration `inner` applies,
/// which are read each time a use is checked.
fn sockets(wasi: &mut WasiCtxBuilder, grants: &Grants, connects: Connects, inner: Weak<Inner>) {
    let Sockets {
        listen,
        loopback,
        connect,
        hostnames: network,
    } = grants.sockets.clone();
    if listen.is_empty() && loopback.is_empty() && connect.is_empty() && !network {
        return;
    }
    wasi.allow_tcp(true);
    wasi.socket_addr_check(move |address, using| -> Check {
        let (public, reached) = if network {
            networked(&inner)
        } else {
            (BTreeSet::new(), BTreeSet::new())
        };
        let port = address.port();
        let listens = listen.contains(&port)
            || public.contains(&port)
            || (address.ip().is_loopback() && loopback.contains(&port));
        let connecting = !connect.is_empty() || !reached.is_empty();
        let granted = match using {
            SocketAddrUse::TcpBind => listens || (port == 0 && connecting),
            SocketAddrUse::TcpListen => listens,
            SocketAddrUse::TcpAccept => true,
            SocketAddrUse::TcpConnect if address.ip().is_loopback() && reached.contains(&port) => {
                true
            }
            SocketAddrUse::TcpConnect => connects.reaches(address),
            SocketAddrUse::UdpBind | SocketAddrUse::UdpSend | SocketAddrUse::UdpReceive => false,
        };
        Box::pin(std::future::ready(granted))
    });
}

/// Returns the ports that the hosts' `hostnames` grant gives a component on `inner`'s host,
/// according to the declaration `inner` applies: the public ports it listens on, if the host is
/// an edge, and the loopback ports it connects to, which its own host's hostnames reach.
fn networked(inner: &Weak<Inner>) -> (BTreeSet<u16>, BTreeSet<u16>) {
    let Some(inner) = inner.upgrade() else {
        return (BTreeSet::new(), BTreeSet::new());
    };
    let (Some(declaration), Some(host)) = (inner.declaration(), inner.identity.host()) else {
        return (BTreeSet::new(), BTreeSet::new());
    };
    let public = if declaration.edges.contains(host) {
        declaration.public()
    } else {
        BTreeSet::new()
    };
    let reached = declaration
        .hosts
        .get(host)
        .map(schema::declaration::Host::reached)
        .unwrap_or_default();
    (public, reached)
}

/// The result of a socket check: whether the use of an address is granted.
type Check = Pin<Box<dyn Future<Output = bool> + Send + Sync>>;

/// The destinations a component's `connect` grant allows: each listed host, an address or a DNS
/// name, with its port, and the addresses each name last resolved to that the name
/// [`reaches`](web::reaches), as resolved by the component's own lookup. Clones share the
/// resolved addresses.
#[derive(Clone)]
pub(crate) struct Connects {
    /// Each host and port listed in the grant as `host:port`. An entry without a port is ignored.
    granted: Arc<[(String, u16)]>,
    /// For each name in `granted`, the addresses it last resolved to that it reaches.
    resolved: Arc<Mutex<BTreeMap<String, Vec<IpAddr>>>>,
    /// The resolver for names.
    internet: Arc<dyn web::Internet>,
}

impl Connects {
    /// Returns the destinations allowed by `connect`, a grant's `host:port` entries, with names
    /// resolved through `internet`.
    fn new(connect: &[String], internet: Arc<dyn web::Internet>) -> Connects {
        let granted = connect.iter().filter_map(|stated| {
            let (host, port) = stated.rsplit_once(':')?;
            let host = host.trim_start_matches('[').trim_end_matches(']');
            Some((host.to_ascii_lowercase(), port.parse().ok()?))
        });
        Connects {
            granted: granted.collect(),
            resolved: Arc::default(),
            internet,
        }
    }

    /// Returns whether a connection to `address` is granted ([`connects`]).
    fn reaches(&self, address: SocketAddr) -> bool {
        connects(&self.granted, &self.resolved.lock(), address)
    }

    /// Returns the addresses `name` resolves to. An address resolves to itself. A name listed in
    /// the grant resolves to the addresses the internet returns for it that it
    /// [`reaches`](web::reaches), and a connection is then allowed to those addresses.
    ///
    /// # Errors
    ///
    /// Returns [`LookupError::AccessDenied`] if the grant does not list the name or the name
    /// reaches none of its addresses, and [`LookupError::NameUnresolvable`] if it does not
    /// resolve.
    async fn resolve(&self, name: &str) -> Result<Vec<IpAddr>, LookupError> {
        let bare = name.trim_start_matches('[').trim_end_matches(']');
        if let Ok(address) = bare.parse::<IpAddr>() {
            return Ok(vec![address]);
        }
        let name = name.to_ascii_lowercase();
        if !self.granted.iter().any(|(host, _)| *host == name) {
            return Err(LookupError::AccessDenied);
        }
        let resolved = self.internet.resolve(&name).await.map_err(|error| {
            tracing::debug!("failed to resolve `{name}`: {error}");
            LookupError::NameUnresolvable
        })?;
        let reached: Vec<IpAddr> = resolved
            .into_iter()
            .map(|address| address.to_canonical())
            .filter(|address| web::reaches(&name, *address))
            .collect();
        self.resolved.lock().insert(name, reached.clone());
        if reached.is_empty() {
            return Err(LookupError::AccessDenied);
        }
        Ok(reached)
    }
}

/// Returns whether a connection to `address` is allowed by `granted`, the hosts and ports listed
/// in a `connect` grant, given that `resolved` contains, for each name, the addresses it last
/// resolved to that it reaches. A connection is allowed if an entry has `address`'s port and
/// either its host is `address` or it is a name that resolved to `address`.
fn connects(
    granted: &[(String, u16)],
    resolved: &BTreeMap<String, Vec<IpAddr>>,
    address: SocketAddr,
) -> bool {
    let ip = address.ip().to_canonical();
    granted.iter().any(|(host, port)| {
        let stated = host.parse::<IpAddr>().map(|stated| stated.to_canonical());
        let named = resolved.get(host).is_some_and(|named| named.contains(&ip));
        *port == address.port() && (stated == Ok(ip) || named)
    })
}

/// The kernel's implementation of `wasi:sockets/ip-name-lookup`, backed by an instance's
/// [`Connects`].
struct Lookup;

impl HasData for Lookup {
    type Data<'a> = &'a Connects;
}

impl ip_name_lookup::Host for &Connects {}

impl<T> ip_name_lookup::HostWithStore<T> for Lookup {
    async fn resolve_addresses(
        accessor: &Accessor<T, Self>,
        name: String,
    ) -> wasmtime::Result<Result<Vec<IpAddress>, LookupError>> {
        let connects = accessor.with(|mut access| access.get().clone());
        let resolved = connects.resolve(&name).await;
        Ok(resolved.map(|addresses| addresses.into_iter().map(IpAddress::from).collect()))
    }
}

/// Returns the randomness seed of the `generation`th instance of `name` on `host`, derived from
/// the kernel's `seed`.
fn random(seed: &[u8; 32], host: &str, name: &str, generation: u64) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key("locket 2026-12-11 component randomness");
    hasher.update(seed);
    hasher.update(host.as_bytes());
    hasher.update(&[0]);
    hasher.update(name.as_bytes());
    hasher.update(&generation.to_le_bytes());
    hasher.finalize().into()
}

/// The size of a table element in wasmtime, in bytes: the size of a pointer.
const ELEMENT: usize = size_of::<usize>();

/// The memory an instance uses, in bytes, across its linear memories and its tables, limited by
/// its declared `memory`. Each table element counts as [`ELEMENT`] bytes. A growth that the
/// limiter allows but wasmtime then fails to perform remains counted.
pub(crate) struct Memory {
    limit: usize,
    used: usize,
}

impl Memory {
    /// Grows one memory or table from `current` bytes to `desired` bytes if both `maximum`, the
    /// memory's or table's own limit, and the instance's limit allow it. Returns whether the
    /// growth is allowed.
    fn grow(&mut self, current: usize, desired: usize, maximum: Option<usize>) -> bool {
        let used = self.used.saturating_sub(current).saturating_add(desired);
        if used > self.limit || maximum.is_some_and(|maximum| desired > maximum) {
            return false;
        }
        self.used = used;
        true
    }
}

impl ResourceLimiter for Memory {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(self.grow(current, desired, maximum))
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let bytes = |elements: usize| elements.saturating_mul(ELEMENT);
        Ok(self.grow(bytes(current), bytes(desired), maximum.map(bytes)))
    }
}

/// A component's standard error, each line of which the kernel records as a diagnostic.
struct Diagnostics {
    inner: Weak<Inner>,
    component: Name,
}

impl IsTerminal for Diagnostics {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for Diagnostics {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(Lines {
            inner: self.inner.clone(),
            component: self.component.clone(),
            line: Vec::new(),
        })
    }
}

/// The maximum length of a line of standard error, in bytes. A longer line is split into parts.
const LONGEST_LINE: usize = 4096;

/// A writer for a component's standard error, which sends each complete line written to it to
/// the kernel.
struct Lines {
    inner: Weak<Inner>,
    component: Name,
    /// The line written so far.
    line: Vec<u8>,
}

impl Lines {
    /// Sends the line written so far to the kernel, and starts the next line.
    fn send(&mut self) {
        let line = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&line);
        if let Some(inner) = self.inner.upgrade() {
            inner.diagnostic(&self.component, line.trim_end_matches('\r'));
        }
    }
}

impl AsyncWrite for Lines {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        for &byte in bytes {
            if byte == b'\n' {
                self.send();
            } else {
                self.line.push(byte);
                if self.line.len() == LONGEST_LINE {
                    self.send();
                }
            }
        }
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.line.is_empty() {
            self.send();
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::{IpAddr, SocketAddr};

    use wasmtime::ResourceLimiter as _;

    use super::{ELEMENT, Memory, connects};

    /// Returns `text` as a socket address.
    fn at(text: &str) -> SocketAddr {
        text.parse().expect("a socket address")
    }

    /// The entries of a grant of the address `127.0.0.1:7843` and the name
    /// `db.example.org:5432`.
    fn granted() -> Vec<(String, u16)> {
        vec![
            ("127.0.0.1".to_owned(), 7843),
            ("db.example.org".to_owned(), 5432),
        ]
    }

    #[test]
    fn a_connect_grant_of_an_address_reaches_that_address_at_its_port() {
        let resolved = BTreeMap::new();
        assert!(connects(&granted(), &resolved, at("127.0.0.1:7843")));
        assert!(connects(
            &granted(),
            &resolved,
            at("[::ffff:127.0.0.1]:7843")
        ));
        assert!(!connects(&granted(), &resolved, at("127.0.0.1:7844")));
    }

    #[test]
    fn a_connect_grant_of_a_name_reaches_only_what_the_name_resolved_to() {
        let address: IpAddr = "192.0.2.7".parse().expect("an address");
        assert!(!connects(
            &granted(),
            &BTreeMap::new(),
            at("192.0.2.7:5432")
        ));
        let resolved = BTreeMap::from([("db.example.org".to_owned(), vec![address])]);
        assert!(connects(&granted(), &resolved, at("192.0.2.7:5432")));
        assert!(!connects(&granted(), &resolved, at("192.0.2.7:5433")));
        assert!(!connects(&granted(), &resolved, at("192.0.2.8:5432")));
    }

    #[test]
    fn tables_and_memories_share_the_declared_memory() {
        let mut memory = Memory {
            limit: 1 << 20,
            used: 0,
        };
        assert_eq!(memory.memory_growing(0, 1 << 19, None).ok(), Some(true));
        let elements = (1 << 19) / ELEMENT;
        assert_eq!(memory.table_growing(0, elements, None).ok(), Some(true));
        assert_eq!(
            memory.table_growing(elements, elements + 1, None).ok(),
            Some(false)
        );
        assert_eq!(
            memory.memory_growing(1 << 19, 1 << 20, None).ok(),
            Some(false)
        );
    }

    #[test]
    fn a_growth_past_its_own_maximum_is_refused_and_not_counted() {
        let mut memory = Memory {
            limit: 1 << 20,
            used: 0,
        };
        assert_eq!(
            memory.memory_growing(0, 1 << 17, Some(1 << 16)).ok(),
            Some(false)
        );
        assert_eq!(memory.memory_growing(0, 1 << 20, None).ok(), Some(true));
    }
}
