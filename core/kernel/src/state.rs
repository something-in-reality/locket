//! What an instance of a component can reach: its store's [`State`], and the linker for its
//! imports.

use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use rand::SeedableRng as _;
use rand::rngs::StdRng;
use schema::declaration::World;
use schema::interface::filesystem::PREOPENS;
use schema::interface::sockets::{IP_NAME_LOOKUP, TYPES};
use schema::{Interface, Name};
use tokio::io::AsyncWrite;
use wasmtime::component::{Linker, ResourceTable};
use wasmtime::error::Context as _;
use wasmtime::{ResourceLimiter, bail};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxView, WasiView};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

use crate::component::Installed;
use crate::setting::environment;
use crate::{Handle, Output, engine, link, names, signer, web};

/// The directory of a component's own, as it sees it.
const STATE: &str = "/state";

/// The contents of an instance's store.
pub struct State {
    wasi: WasiCtx,
    pub(crate) table: ResourceTable,
    http: WasiHttpCtx,
    pub(crate) handle: Handle,
    pub(crate) memory: Memory,
}

/// What defines the functions of an interface of `wasi:sockets` in a component's linker.
pub(crate) type Network =
    dyn Fn(&mut Linker<State>, &Interface) -> wasmtime::Result<()> + Send + Sync;

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("component", self.handle.component())
            .finish_non_exhaustive()
    }
}

impl State {
    pub(crate) fn new(handle: &Handle, installed: &Installed) -> wasmtime::Result<State> {
        let (common, name) = (&handle.common, handle.component());
        let component = &installed.component;
        let world = &component.world;
        let mut wasi = WasiCtx::builder();
        let lines = Lines {
            output: Arc::clone(&common.output),
            component: name.clone(),
        };
        wasi.stdout(lines.clone());
        wasi.stderr(lines);
        common.clock.give(&mut wasi);
        // On an ordered kernel, each file operation runs in place, ordered with every other task.
        // Otherwise it runs on tokio's blocking threads, which is wasmtime-wasi's default.
        wasi.allow_blocking_current_thread(common.ordered);
        let seed = handle.randomness();
        wasi.secure_random(StdRng::from_seed(seed));
        wasi.insecure_random(StdRng::from_seed(blake3::hash(&seed).into()));
        wasi.insecure_random_seed(u128::from_le_bytes(
            seed[..16].try_into().expect("16 bytes"),
        ));
        if world.is_root() {
            wasi.preopened_dir(&common.directories.root, "/", FsPerms::ReadWrite)
                .context("failed to open the host's root")?;
        }
        if world.imports(&PREOPENS) {
            let directory = &common.directories.state.join(name.as_str());
            std::fs::create_dir_all(directory).context("failed to create the state directory")?;
            wasi.preopened_dir(directory, STATE, FsPerms::ReadWrite)
                .context("failed to open the state directory")?;
        }
        for (name, value) in environment(&common.identity, name, installed) {
            wasi.env(name, value);
        }
        if world.is_networked() {
            wasi.inherit_network();
            wasi.allow_tcp(true);
            wasi.allow_ip_name_lookup(true);
        }
        Ok(State {
            wasi: wasi.build(),
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            handle: handle.clone(),
            memory: Memory {
                limit: usize::try_from(component.memory).unwrap_or(usize::MAX),
                used: 0,
            },
        })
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

impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.handle,
        }
    }
}

/// Returns the linker for the imports of `component`, each of which must be in its `world`, or one
/// that a language's runtime adds to it ([`names::ambient`]), and is answered through the instance's [`Handle`].
pub(crate) fn linker(
    network: Option<&Network>,
    world: &World,
    component: &wasmtime::component::Component,
) -> wasmtime::Result<Linker<State>> {
    let engine = engine::engine();
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p3::cli::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::filesystem::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::sockets::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    signer::add_to_linker(&mut linker)?;
    web::add_to_linker(&mut linker)?;
    if let Some(network) = network.filter(|_| world.is_networked()) {
        linker.allow_shadowing(true);
        for interface in [TYPES, IP_NAME_LOOKUP] {
            network(&mut linker, &interface)?;
        }
        linker.allow_shadowing(false);
    }
    for (imported, item) in component.component_type().imports(engine) {
        if link::types_only(&item.ty, engine) {
            linker.instance(imported)?;
            continue;
        }
        let import = (imported.parse::<Interface>().ok())
            .filter(|import| names::ambient(import) || within(world, import));
        let Some(import) = import else {
            bail!("`{imported}` is not in its world");
        };
        if names::served(&import) {
            continue;
        }
        link::link(&mut linker, &import, item.ty)?;
    }
    Ok(linker)
}

/// Returns whether `world` imports an interface that serves `import`, as a component may be built with an
/// earlier version than its world names.
fn within(world: &World, import: &Interface) -> bool {
    world.imports.iter().any(|within| within.serves(import))
}

/// The bytes of a table's element in wasmtime: a pointer.
const ELEMENT: usize = size_of::<usize>();

/// The bytes an instance uses, across its linear memories and its tables. A growth that is allowed
/// and that wasmtime then fails to perform remains counted.
pub(crate) struct Memory {
    limit: usize,
    used: usize,
}

impl Memory {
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

#[derive(Clone)]
struct Lines {
    output: Output,
    component: Name,
}

impl IsTerminal for Lines {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for Lines {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(Writer {
            lines: self.clone(),
            line: Vec::new(),
        })
    }
}

/// In bytes. A longer line is split.
const LONGEST_LINE: usize = 4096;

struct Writer {
    lines: Lines,
    line: Vec<u8>,
}

impl Writer {
    fn end(&mut self) {
        let line = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&line);
        (self.lines.output)(&self.lines.component, line.trim_end_matches('\r'));
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.line.is_empty() {
            self.end();
        }
    }
}

impl AsyncWrite for Writer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        for &byte in bytes {
            if byte == b'\n' {
                self.end();
            } else {
                self.line.push(byte);
                if self.line.len() == LONGEST_LINE {
                    self.end();
                }
            }
        }
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use wasmtime::ResourceLimiter as _;

    use super::{ELEMENT, Memory};

    #[test]
    fn tables_and_memories_share_the_declared_memory() {
        let (half, limit) = (1 << 19, 1 << 20);
        let mut memory = Memory { limit, used: 0 };
        let elements = half / ELEMENT;
        assert_eq!(memory.memory_growing(0, half, None).ok(), Some(true));
        let past_its_own_maximum = memory.table_growing(0, elements, Some(elements - 1));
        assert_eq!(past_its_own_maximum.ok(), Some(false));
        assert_eq!(memory.table_growing(0, elements, None).ok(), Some(true));
        let more = memory.table_growing(elements, elements + 1, None);
        assert_eq!(more.ok(), Some(false));
        assert_eq!(memory.memory_growing(half, limit, None).ok(), Some(false));
    }
}
