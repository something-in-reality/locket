//! What an instance of a component reaches: its store's [`State`], built from its grants, and the
//! linker of its imports, each native component's linked by the native through an [`Importer`].

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs as _};
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use http::Extensions;
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use schema::declaration::{Component, Declaration, Grants, Mode, Sockets, Source};
use schema::{Name, Principal};
use tokio::io::AsyncWrite;
use wasmtime::component::{Linker, ResourceTable};
use wasmtime::{ResourceLimiter, bail, format_err};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream};
use wasmtime_wasi::sockets::SocketAddrUse;
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_config::{WasiConfig, WasiConfigVariables};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

use crate::clock::{Monotonic, Wall};
use crate::inner::Inner;
use crate::{link, names, runtime, web};

/// What an instance's store holds: its WASI context within its grants, the table its resources
/// live in, a native component's among them, and each native component's slot: what its host
/// functions reach for this component.
pub struct State {
    wasi: WasiCtx,
    pub(crate) table: ResourceTable,
    http: WasiHttpCtx,
    /// The hooks of `wasi:http/client`: the hosts its grant names.
    client: web::Client,
    /// The hooks of an imported `wasi:http/handler`: the kernel, which routes by name.
    router: web::Router,
    config: WasiConfigVariables,
    slots: Extensions,
    pub(crate) memory: Memory,
}

/// Why an instance's state is not made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A directory of a `filesystem` grant does not open.
    #[error("grant `{path}` does not open")]
    Grant {
        path: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The component's state directory is not made, or does not open.
    #[error("the state directory does not open")]
    State(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A sealed setting does not open.
    #[error(transparent)]
    Setting(#[from] crate::setting::Error),
}

/// A component that imports an interface of a native component, as the native links it: the
/// component, its linker, and the slots of its instances' state.
pub struct Importer<'a> {
    /// The principal the component acts as.
    pub principal: &'a Principal,
    /// The component as the declaration states it: its world and its grants.
    pub component: &'a Component,
    /// The linker of its imports.
    pub linker: &'a mut Linker<State>,
    slots: &'a mut Extensions,
}

impl fmt::Debug for Importer<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Importer")
            .field("principal", &self.principal)
            .finish_non_exhaustive()
    }
}

impl Importer<'_> {
    /// Puts `value` in the slot of its type in the state of each instance of the component,
    /// where [`State::slot`] returns it: what the native's host functions reach.
    pub fn slot<X: Clone + Send + Sync + 'static>(&mut self, value: X) {
        self.slots.insert(value);
    }
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("component", &self.router.component)
            .finish_non_exhaustive()
    }
}

impl State {
    /// Returns the instance's resource table: where native code that calls an export pushes the
    /// resources it hands the instance ([`Kernel::export`](crate::Kernel::export)).
    pub fn table(&mut self) -> &mut ResourceTable {
        &mut self.table
    }

    /// Returns the instance's resource table, and the value of type `X` a native component put in
    /// its slot as it linked the instance's component ([`Importer::slot`]): the projection a
    /// native's bindings' `add_to_linker` is given.
    ///
    /// # Panics
    ///
    /// Panics where no native put a value of type `X`: a native's host function runs only where
    /// the native linked it, and the native puts its slot as it links.
    pub fn slot<X: Send + Sync + 'static>(&mut self) -> (&mut ResourceTable, &X) {
        let slot = self
            .slots
            .get::<X>()
            .expect("a native puts its slot as it links its host functions");
        (&mut self.table, slot)
    }

    /// Returns the state of the `generation`th instance of the component `name`, which
    /// `component` states in `declaration`, on `inner`'s host, with the slots its natives put.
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
        slots: Extensions,
    ) -> Result<State, Error> {
        let grants = &component.grants;
        let mut wasi = WasiCtx::builder();
        wasi.inherit_stdout();
        wasi.stderr(Diagnostics {
            inner: Arc::downgrade(inner),
            component: name.clone(),
        });
        wasi.wall_clock(Wall(inner.clock.clone()));
        wasi.monotonic_clock(Monotonic(inner.clock.clone()));
        if let Some(seed) = inner.seed {
            let seed = random(seed, &inner.host, name, generation);
            wasi.secure_random(StdRng::from_seed(seed));
            wasi.insecure_random(StdRng::from_seed(blake3::hash(&seed).into()));
            wasi.insecure_random_seed(u128::from_le_bytes(
                seed[..16].try_into().expect("16 bytes"),
            ));
        }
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
        sockets(&mut wasi, grants, Arc::downgrade(inner));
        Ok(State {
            wasi: wasi.build(),
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            client: web::Client {
                hosts: grants.http.clone(),
                #[cfg(feature = "test-utils")]
                vendors: inner.vendors.clone(),
            },
            router: web::Router {
                inner: Arc::downgrade(inner),
                component: name.clone(),
            },
            config: crate::setting::variables(&inner.identity, declaration, name, component)?,
            slots,
            memory: Memory {
                limit: usize::try_from(component.memory).unwrap_or(usize::MAX),
                used: 0,
            },
        })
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

/// Returns the linker of the imports of `component`, the component `name` of `declaration` on
/// `inner`'s host, and the slots its natives put: an interface of types alone linked empty, each
/// other import in its world or of a package served with no grant, a `wasi:` interface but
/// `wasi:http/handler` the kernel's, one a native component exports linked by that component, and
/// any other linked to its route.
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
) -> wasmtime::Result<(Linker<State>, Extensions)> {
    let engine = runtime::engine();
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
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
        match declaration
            .components
            .get(target)
            .map(|target| &target.source)
        {
            Some(Source::Native) => {
                natives.insert(target);
            }
            _ => link::link(&mut linker, component, import, inner.route(name, import))?,
        }
    }
    let principal = inner.identity.principal(name);
    let mut slots = Extensions::new();
    for native in natives {
        let native = inner
            .natives
            .get(native)
            .ok_or_else(|| format_err!("the native component `{native}` is not in this kernel"))?;
        native.link(&mut Importer {
            principal: &principal,
            component: stated,
            linker: &mut linker,
            slots: &mut slots,
        })?;
    }
    Ok((linker, slots))
}

/// Grants `wasi:sockets` the TCP ports `grants` listens on, for any address or for the loopback
/// address alone, and the addresses it connects to; and, where it grants the hosts' `network`,
/// the ports the declaration `inner` applies states, as each use is checked.
fn sockets(wasi: &mut WasiCtxBuilder, grants: &Grants, inner: Weak<Inner>) {
    let Sockets {
        listen,
        loopback,
        connect,
        network,
    } = grants.sockets.clone();
    if listen.is_empty() && loopback.is_empty() && connect.is_empty() && !network {
        return;
    }
    wasi.allow_tcp(true);
    wasi.allow_ip_name_lookup(!connect.is_empty());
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
            SocketAddrUse::TcpConnect => return connects(connect.clone(), address),
            SocketAddrUse::UdpBind | SocketAddrUse::UdpSend | SocketAddrUse::UdpReceive => false,
        };
        Box::pin(std::future::ready(granted))
    });
}

/// Returns what the hosts' `network` grants a component of `inner`'s host, by the declaration
/// it applies: the public ports it listens on, where the host is an edge, and the ports of the
/// loopback address it connects to, which its own host's names reach.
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

/// Returns whether `address` is one of the addresses `connect` names, each `host:port`.
fn connects(connect: Vec<String>, address: SocketAddr) -> Check {
    if connect.iter().any(|granted| granted.parse() == Ok(address)) {
        return Box::pin(std::future::ready(true));
    }
    let resolved = tokio::task::spawn_blocking(move || {
        connect.iter().any(|granted| {
            granted
                .to_socket_addrs()
                .is_ok_and(|mut resolved| resolved.any(|one| one == address))
        })
    });
    Box::pin(async move { resolved.await.unwrap_or(false) })
}

/// Returns the seed of the randomness of the `generation`th instance of `name` on `host`, from
/// the kernel's `seed`.
fn random(seed: u64, host: &str, name: &str, generation: u64) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key("locket 2026-12-08 component randomness");
    hasher.update(&seed.to_le_bytes());
    hasher.update(host.as_bytes());
    hasher.update(&[0]);
    hasher.update(name.as_bytes());
    hasher.update(&generation.to_le_bytes());
    hasher.finalize().into()
}

/// The memory an instance holds, bounded across its memories.
pub(crate) struct Memory {
    limit: usize,
    used: usize,
}

impl ResourceLimiter for Memory {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        _: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let used = self.used.saturating_sub(current).saturating_add(desired);
        if used > self.limit {
            return Ok(false);
        }
        self.used = used;
        Ok(true)
    }

    fn table_growing(&mut self, _: usize, _: usize, _: Option<usize>) -> wasmtime::Result<bool> {
        Ok(true)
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
