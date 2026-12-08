//! What an instance of a component reaches: its store's [`State`], built from its grants, and the
//! linker of its imports.

use std::net::{SocketAddr, ToSocketAddrs as _};
use std::sync::Arc;

use locket::declaration::{Component, Declaration, Grants, Mode};
use locket::{Error, Interface};
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use wasmtime::ResourceLimiter;
use wasmtime::component::{HasData, Linker, ResourceTable};
use wasmtime_wasi::sockets::SocketAddrUse;
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_config::{WasiConfig, WasiConfigVariables};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

use crate::bindings::{self, Imports, TypesHost};
use crate::clock::{Monotonic, Wall};
use crate::inner::Inner;
use crate::{Proc, names, web};

/// What an instance's store holds.
pub(crate) struct State {
    wasi: WasiCtx,
    table: ResourceTable,
    http: WasiHttpCtx,
    /// The hooks of `wasi:http/client`: the hosts its grant names.
    client: web::Client,
    /// The hooks of an imported `wasi:http/handler`: the kernel, which routes by name.
    router: web::Router,
    config: WasiConfigVariables,
    /// The programs its grant `proc` names.
    pub(crate) programs: Vec<String>,
    pub(crate) proc: Arc<dyn Proc>,
    pub(crate) memory: Memory,
}

/// The kernel's own imports, as the bindings' [`HasData`].
pub(crate) struct HasProc;

impl HasData for HasProc {
    type Data<'a> = &'a mut State;
}

impl TypesHost for &mut State {}

impl State {
    /// Returns the state of the `generation`th instance of the component `name`, which
    /// `component` states, on `inner`'s host.
    ///
    /// # Errors
    ///
    /// Returns why a grant's directory does not open, or a sealed setting does not.
    pub(crate) fn new(
        inner: &Arc<Inner>,
        declaration: &Declaration,
        name: &str,
        component: &Component,
        generation: u64,
    ) -> Result<State, String> {
        let grants = &component.grants;
        let mut wasi = WasiCtx::builder();
        wasi.inherit_stdout().inherit_stderr();
        wasi.wall_clock(Wall(inner.clock.clone()));
        wasi.monotonic_clock(Monotonic(inner.clock.clone()));
        if let Some(seed) = inner.seed {
            let seed = random(seed, inner.principal(), name, generation);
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
                .map_err(|error| format!("grant `{path}` does not open: {error:#}"))?;
        }
        if grants.state {
            let directory = inner.directories.state.join(name);
            std::fs::create_dir_all(&directory)
                .map_err(|error| format!("state directory does not open: {error}"))?;
            wasi.preopened_dir(&directory, "/state", FsPerms::ReadWrite)
                .map_err(|error| format!("state directory does not open: {error:#}"))?;
        }
        sockets(&mut wasi, grants);
        Ok(State {
            wasi: wasi.build(),
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            client: web::Client {
                hosts: grants.http.clone(),
            },
            router: web::Router {
                inner: Arc::downgrade(inner),
                component: name.to_owned(),
            },
            config: crate::setting::variables(&inner.keys, declaration, name, component)?,
            programs: grants.proc.clone(),
            proc: inner.proc.clone(),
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

/// Grants `wasi:sockets` the TCP ports `grants` listens on and the addresses it connects to.
fn sockets(wasi: &mut WasiCtxBuilder, grants: &Grants) {
    let (listen, connect) = (
        grants.sockets.listen.clone(),
        grants.sockets.connect.clone(),
    );
    if listen.is_empty() && connect.is_empty() {
        return;
    }
    wasi.allow_tcp(true);
    wasi.allow_ip_name_lookup(!connect.is_empty());
    wasi.socket_addr_check(move |address, using| -> Check {
        let granted = match using {
            SocketAddrUse::TcpBind => {
                listen.contains(&address.port()) || (address.port() == 0 && !connect.is_empty())
            }
            SocketAddrUse::TcpListen => listen.contains(&address.port()),
            SocketAddrUse::TcpAccept => true,
            SocketAddrUse::TcpConnect => return connects(connect.clone(), address),
            SocketAddrUse::UdpBind | SocketAddrUse::UdpSend | SocketAddrUse::UdpReceive => false,
        };
        Box::pin(std::future::ready(granted))
    });
}

/// What a socket check answers: whether the use of an address is granted.
type Check = std::pin::Pin<Box<dyn Future<Output = bool> + Send + Sync>>;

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

/// Returns the seed of the randomness of the `generation`th instance of `name` on `principal`'s
/// kernel, from the kernel's `seed`.
fn random(seed: u64, principal: &locket::Principal, name: &str, generation: u64) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key("locket 2026-12-08 component randomness");
    hasher.update(&seed.to_le_bytes());
    hasher.update(principal.to_string().as_bytes());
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

/// Returns the linker of the imports of `component`, the component `name` on `inner`'s host.
///
/// # Errors
///
/// Returns wasmtime's error where an import cannot be defined.
pub(crate) fn linker(
    inner: &Arc<Inner>,
    name: &str,
    component: &wasmtime::component::Component,
) -> wasmtime::Result<Linker<State>> {
    let engine = crate::runtime::engine();
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_config::add_to_linker(&mut linker, State::config)?;
    Imports::add_to_linker::<State, HasProc>(&mut linker, |state| state)?;
    for (import, _) in component.component_type().imports(engine) {
        if names::is(import, "wasi:http/handler") {
            web::add_handler_to_linker(&mut linker, import)?;
        } else if let Some((package, interface)) = names::line(import)
            && interface != Interface::Handler
        {
            send(inner, &mut linker, import, name, package, interface)?;
        }
    }
    Ok(linker)
}

/// Defines `send` of `import`, the import `interface` of `package` in `name`'s world: the
/// request delivered where the declaration routes it.
fn send(
    inner: &Arc<Inner>,
    linker: &mut Linker<State>,
    import: &str,
    name: &str,
    package: String,
    interface: Interface,
) -> wasmtime::Result<()> {
    let (inner, name) = (Arc::downgrade(inner), name.to_owned());
    linker
        .instance(import)?
        .func_wrap_concurrent("send", move |_, (request,): (Vec<u8>,)| {
            let (inner, name, package) = (inner.clone(), name.clone(), package.clone());
            Box::pin(async move {
                let response = match inner.upgrade() {
                    Some(inner) => inner.send_from(&name, &package, interface, request).await,
                    None => Err(Error::Retry("kernel stopped".into())),
                };
                Ok((response.map_err(bindings::Error::from),))
            })
        })
}
