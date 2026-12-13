//! What an instance of a component reaches: its store's [`State`], built from its grants, with
//! the context of each native it may import; and the linker of its imports.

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

/// What an instance's store holds: its WASI context within its grants, the table its resources
/// live in, a native component's among them, and the context of each native component it may
/// import, within its grants: what the native's host functions reach.
pub(crate) struct State {
    wasi: WasiCtx,
    pub(crate) table: ResourceTable,
    http: WasiHttpCtx,
    /// The hooks of `wasi:http/client`: the hosts its grant names.
    client: web::Client,
    /// The hooks of an imported `wasi:http/handler`: the kernel, which routes by name.
    router: web::Router,
    config: WasiConfigVariables,
    /// What `log` reaches: the log as the component reaches it, held to its grant by the `log`
    /// host.
    pub(crate) log: log::Log,
    /// What `object` reaches: the containers its grant names.
    pub(crate) object: object::Context,
    /// What `locket:identity` signs with: the component's key, within its grant's audiences.
    pub(crate) identity: Signer,
    /// What `proc` reaches: the programs its grant names.
    pub(crate) proc: proc::Granted,
    /// What `wasi:sockets` connects to: the addresses its `connect` grant states, and those the
    /// names it states resolved to.
    connects: Connects,
    pub(crate) memory: Memory,
}

/// Why an instance's state is not made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A directory of a `filesystem` grant does not open.
    #[error("failed to open granted directory `{path}`")]
    Grant {
        path: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The component's state directory is not made, or does not open.
    #[error("failed to open the state directory")]
    State(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A sealed setting does not open.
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
    /// Returns the state of the `generation`th instance of the component `name`, which
    /// `component` states in `declaration`, on `inner`'s host.
    ///
    /// # Errors
    ///
    /// Returns why a grant's directory does not open, or a sealed setting does not.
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
        // On a runtime of one thread each file operation runs in place, ordered with every other
        // task; on any other, on tokio's blocking threads, wasmtime-wasi's default.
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

    /// Returns what `wasi:sockets/ip-name-lookup` resolves through.
    fn connects(&mut self) -> &Connects {
        &self.connects
    }

    /// Returns the view of `wasi:http` a request through the imported `wasi:http/handler` takes.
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

/// `wasi:http/types` and `wasi:http/client`, whose requests take the client's hooks.
impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.client,
        }
    }
}

/// The interface the kernel serves each component its identity through, as [`names::is`] reads
/// it.
const IDENTITY_NAME: &str = "locket:identity/identity";

/// Returns the linker of the imports of `component`, the component `name` of `declaration` on
/// `inner`'s host: an interface of types alone linked empty, each other import in its world or of
/// a package served with no grant, a `wasi:` interface but `wasi:http/handler` the kernel's
/// (`wasi:sockets/ip-name-lookup` its own, which resolves the names a `connect` grant states), one
/// `log`, `object` or `proc` exports, or `locket:identity`, linked to that native, and any other
/// linked to its route.
///
/// # Errors
///
/// Returns an error where an import is not in its world, no one component exports it, or it
/// cannot be defined.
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

/// Grants `wasi:sockets` the TCP ports `grants` listens on, for any address or for the loopback
/// address alone, and the addresses `connects` reaches; and, where it grants the hosts'
/// `hostnames`, the ports the declaration `inner` applies states, as each use is checked.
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

/// Returns what the hosts' `hostnames` grant a component of `inner`'s host, by the declaration
/// it applies: the public ports it listens on, where the host is an edge, and the ports of the
/// loopback address it connects to, which its own host's hostnames reach.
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

/// What a socket check answers: whether the use of an address is granted.
type Check = Pin<Box<dyn Future<Output = bool> + Send + Sync>>;

/// What a component's `connect` grant reaches: each host it states, an address or a DNS name,
/// with its port; and the addresses each name last resolved to that it [`reaches`](web::reaches),
/// as the component's own lookup resolved it. Clones share what was resolved.
#[derive(Clone)]
pub(crate) struct Connects {
    /// Each host and port the grant states, `host:port`; a statement of no port states nothing.
    granted: Arc<[(String, u16)]>,
    /// The addresses each name of `granted` last resolved to that it reaches.
    resolved: Arc<Mutex<BTreeMap<String, Vec<IpAddr>>>>,
    /// What a name is resolved through.
    internet: Arc<dyn web::Internet>,
}

impl Connects {
    /// Returns what `connect`, a grant's `host:port` statements, reaches, its names resolved
    /// through `internet`.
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

    /// Returns the addresses `name` resolves to: an address, itself; a name the grant states, the
    /// addresses the internet resolves it to that it [`reaches`](web::reaches), which a
    /// connection then reaches.
    ///
    /// # Errors
    ///
    /// Returns [`LookupError::AccessDenied`] where the grant states no such name or it reaches
    /// none of its addresses, and [`LookupError::NameUnresolvable`] where it does not resolve.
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

/// Returns whether a connection to `address` is granted by `granted`, each host and port a
/// `connect` grant states, where `resolved` holds the addresses each name last resolved to that it
/// reaches: a statement of `address`'s port whose host is `address`, or a name that resolved to
/// it.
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

/// `wasi:sockets/ip-name-lookup` as the kernel serves it: over an instance's [`Connects`].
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

/// Returns the seed of the randomness of the `generation`th instance of `name` on `host`, from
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

/// The bytes a table's element holds in wasmtime: a pointer's worth.
const ELEMENT: usize = size_of::<usize>();

/// The memory an instance holds, in bytes, bounded by its declared `memory` across its linear
/// memories and its tables, each table's element [`ELEMENT`] bytes. A growth wasmtime allows and
/// then fails stays counted.
pub(crate) struct Memory {
    limit: usize,
    used: usize,
}

impl Memory {
    /// Grows one memory or table of `current` bytes to `desired`, where `maximum`, its own bound,
    /// and the limit allow it; returns whether they do.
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

/// A component's standard error, each line of which the kernel takes as a diagnostic.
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

/// The longest line of standard error, in bytes; a longer one is taken in parts.
const LONGEST_LINE: usize = 4096;

/// A writer of a component's standard error, which hands the kernel each whole line it is
/// written.
struct Lines {
    inner: Weak<Inner>,
    component: Name,
    /// The line written so far.
    line: Vec<u8>,
}

impl Lines {
    /// Hands the kernel the line written so far, and begins the next.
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

    /// The statements of a grant of the address `127.0.0.1:7843` and the name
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
