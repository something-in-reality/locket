//! The resources an instance of a component can access: its store's [`State`], built from its
//! grants, with the context of each native component it imports, and the linker for its
//! imports.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use rand::SeedableRng as _;
use rand::rngs::StdRng;
use schema::declaration::Instance;
use schema::{Interface, Name, interface};
use tokio::io::AsyncWrite;
use wasmtime::component::{Linker, ResourceTable};
use wasmtime::{ResourceLimiter, bail, format_err};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxView, WasiView};
use wasmtime_wasi_config::{WasiConfig, WasiConfigVariables};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

use crate::assignment::Assignment;
use crate::inner::Inner;
use crate::native::Natives;
use crate::proc::Proc;
use crate::signer::{self, Signer};
use crate::sockets::{self, Sockets, SocketsView};
use crate::{engine, link, names, proc, web};

/// The contents of an instance's store: its WASI context, limited by its grants; the table that
/// contains its resources, including those of native components; and the context of each native
/// component it imports ([`State::extension`]), which determines what the native component's
/// host functions can access. An embedder's [`Sockets`] reaches it through [`State::sockets`].
pub struct State {
    wasi: WasiCtx,
    pub(crate) table: ResourceTable,
    http: WasiHttpCtx,
    /// The hooks of `wasi:http/client`, which admit the authorities listed in the grant.
    client: web::Client,
    /// What `locket:kernel/apps` sends a request to an app through.
    pub(crate) apps: web::Apps,
    config: WasiConfigVariables,
    /// The context of each native component the component imports, as each connected it.
    extensions: http::Extensions,
    /// The signer of `locket:kernel/identity`: the component's keys.
    pub(crate) identity: Signer,
    /// The host's programs, which `locket:kernel/proc` runs for a component granted `unsafe`.
    pub(crate) proc: Arc<dyn Proc>,
    /// What serves `wasi:sockets` to the instance, if its grant allows sockets.
    sockets: Arc<dyn Sockets>,
    pub(crate) memory: Memory,
}

/// An error that prevents an instance's state from being created.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The host's root, which the grant `unsafe` opens at `/`, cannot be opened.
    #[error("failed to open the host's root")]
    Root(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The component's state directory cannot be created or opened.
    #[error("failed to open the state directory")]
    State(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("component", &self.client.component)
            .finish_non_exhaustive()
    }
}

impl State {
    /// Returns the state of a new instance of the component `name` of `assignment`, created from
    /// `instance`, on `inner`'s host, connected to each native component its imports are routed
    /// to, with randomness of its own ([`randomness`]).
    ///
    /// # Errors
    ///
    /// Returns an error if a grant's directory cannot be opened.
    pub(crate) fn new(
        inner: &Arc<Inner>,
        assignment: &Assignment,
        name: &Name,
        instance: &Instance,
    ) -> Result<State, Error> {
        let grants = &instance.grants;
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
        let seed = randomness(inner, name);
        wasi.secure_random(StdRng::from_seed(seed));
        wasi.insecure_random(StdRng::from_seed(blake3::hash(&seed).into()));
        wasi.insecure_random_seed(u128::from_le_bytes(
            seed[..16].try_into().expect("16 bytes"),
        ));
        if grants.r#unsafe {
            wasi.preopened_dir(&inner.directories.root, "/", FsPerms::ReadWrite)
                .map_err(|error| Error::Root(error.into()))?;
        }
        let state = grants
            .state
            .then(|| inner.directories.state.join(name.as_str()));
        if let Some(directory) = &state {
            std::fs::create_dir_all(directory)
                .map_err(|error: io::Error| Error::State(error.into()))?;
            wasi.preopened_dir(directory, "/state", FsPerms::ReadWrite)
                .map_err(|error| Error::State(error.into()))?;
        }
        if grants.sockets {
            wasi.inherit_network();
            wasi.allow_tcp(true);
            wasi.allow_ip_name_lookup(true);
        }
        let principal = inner.identity.principal(name);
        let mut extensions = http::Extensions::new();
        for native in natives(inner, assignment, name).into_values() {
            native.connect(principal.clone(), &mut extensions);
        }
        Ok(State {
            wasi: wasi.build(),
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            client: web::Client {
                inner: Arc::downgrade(inner),
                component: name.clone(),
            },
            apps: web::Apps {
                inner: Arc::downgrade(inner),
            },
            config: crate::setting::variables(&inner.identity, instance, state.as_deref()),
            extensions,
            identity: Signer::of(inner, name),
            proc: inner.proc.clone(),
            sockets: Arc::clone(&inner.sockets),
            memory: Memory {
                limit: (instance.memory).map_or(usize::MAX, |memory| {
                    usize::try_from(memory).unwrap_or(usize::MAX)
                }),
                used: 0,
            },
        })
    }

    /// Returns the context of type `T` that a native component the instance imports added when
    /// it connected ([`Native::connect`](crate::Native::connect)), or `None` if none did.
    pub fn extension<T: Clone + Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// Returns what an embedder's [`Sockets`] reaches of the instance: its resources, and the
    /// [`Sockets`] its kernel was given.
    pub fn sockets(&mut self) -> SocketsView<'_> {
        SocketsView {
            table: &mut self.table,
            sockets: &*self.sockets,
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

/// Returns the linker for the imports of `component`, the component `name` of `assignment` on
/// `inner`'s host. An interface that contains only types is linked as an empty instance. Every
/// other import must be in the component's world or belong to a package provided without a
/// grant. A `wasi:` interface is linked to the kernel's implementation: `wasi:sockets` to the
/// kernel's [`Sockets`] for a component with the grant and to wasmtime-wasi's, which refuse every
/// use, for any other ([`sockets`]), and `wasi:http/client` to the exporter of `wasi:http/client`
/// on this kernel. `locket:kernel/identity` and `locket:kernel/apps` are the kernel's
/// ([`names::served`]), as is `locket:kernel/proc`, which only a component granted `unsafe`
/// links. An import routed to a registered native component is linked by that component. Any
/// other import is linked to its route.
///
/// # Errors
///
/// Returns an error if an import is not in the component's world, no single component exports
/// it, or it cannot be defined, and [`proc::Ungranted`] if the component imports
/// `locket:kernel/proc` without the grant `unsafe`.
pub(crate) fn linker(
    inner: &Arc<Inner>,
    assignment: &Assignment,
    name: &Name,
    component: &wasmtime::component::Component,
) -> wasmtime::Result<Linker<State>> {
    let engine = engine::engine();
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::cli::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::filesystem::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_config::add_to_linker(&mut linker, State::config)?;
    signer::add_to_linker(&mut linker)?;
    web::add_to_linker(&mut linker)?;
    for native in natives(inner, assignment, name).into_values() {
        native.add_to_linker(&mut linker)?;
    }
    let declared = assignment
        .components
        .get(name)
        .map(|component| &component.instance)
        .ok_or_else(|| format_err!("no component `{name}`"))?;
    if declared.grants.r#unsafe {
        proc::add_to_linker(&mut linker)?;
    }
    sockets::add_to_linker(&mut linker, &*inner.sockets, declared.grants.sockets)?;
    for (imported, item) in component.component_type().imports(engine) {
        if link::types_only(&item.ty, engine) {
            linker.instance(imported)?;
            continue;
        }
        let import = (imported.parse::<Interface>().ok())
            .filter(|import| names::ungranted(import) || declared.world.imports.contains(import));
        let Some(import) = import else {
            bail!("`{imported}` is not in its world");
        };
        if import.eq_ignore_version(&interface::kernel::PROC) && !declared.grants.r#unsafe {
            return Err(proc::Ungranted.into());
        }
        if names::served(&import) {
            continue;
        }
        let route = assignment
            .route(name, &import)
            .ok_or_else(|| format_err!("no one component exports `{import}`"))?;
        if inner.natives.contains_key(&route.target) {
            continue;
        }
        link::link(&mut linker, component, &import, inner.route(name, &import))?;
    }
    Ok(linker)
}

/// Returns the registered native components that `assignment` routes an import of the component
/// `name` to, by name.
fn natives(inner: &Inner, assignment: &Assignment, name: &Name) -> Natives {
    let imports = (assignment.components.get(name))
        .into_iter()
        .flat_map(|component| &component.instance.world.imports);
    let targets = imports.filter_map(|import| assignment.route(name, import));
    let registered = targets.filter_map(|route| {
        let native = inner.natives.get(&route.target)?;
        Some((route.target.clone(), Arc::clone(native)))
    });
    registered.collect::<BTreeMap<_, _>>()
}

/// Returns the randomness seed of a new instance of the component `name` on the kernel `inner`,
/// derived from the kernel's seed, the kernel's name, the component's name and the number of
/// instances the kernel created before it. No two instances of a kernel draw the same randomness:
/// neither a replacement and the instance it replaces nor two that follow a trap.
fn randomness(inner: &Inner, name: &Name) -> [u8; 32] {
    let instance = inner
        .instances
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut hasher = blake3::Hasher::new_derive_key("locket 2026-12-11 component randomness");
    hasher.update(&inner.seed);
    hasher.update(inner.identity.name().as_bytes());
    hasher.update(&[0]);
    hasher.update(name.as_bytes());
    hasher.update(&instance.to_le_bytes());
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

    use schema::test::SITE;
    use wasmtime::ResourceLimiter as _;

    use super::{ELEMENT, Memory, randomness};

    #[tokio::test(start_paused = true)]
    async fn no_two_instances_of_a_component_on_a_kernel_draw_the_same_randomness() {
        let directory = tempfile::tempdir().expect("a directory");
        let kernel = crate::fixture::operator(directory.path(), None, BTreeMap::new())
            .seed(7)
            .start()
            .await
            .expect("the kernel starts");
        let first = randomness(&kernel.inner, &SITE);
        let replacement = randomness(&kernel.inner, &SITE);
        assert_ne!(first, replacement);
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
