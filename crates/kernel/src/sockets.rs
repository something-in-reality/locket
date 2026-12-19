//! `wasi:sockets`: a grant, and what serves it.
//!
//! The `sockets` grant is the kernel's whole part: an instance whose component has it may open
//! any TCP socket and resolve any name, and every other instance may do neither. UDP is refused to
//! every instance. wasmtime-wasi serves the interface over the host's network ([`SystemSockets`]),
//! checking each use against the instance's WASI context, which the kernel builds from the grant.
//! An embedder that is not a host, such as a simulation, gives the kernel its own [`Sockets`],
//! which serves the instances that have the grant ([`Builder::sockets`](crate::Builder::sockets)).

use std::any::Any;
use std::fmt;

use wasmtime::component::{Linker, ResourceTable};

use crate::state::State;

/// What serves `wasi:sockets` to an instance whose component has the `sockets` grant.
pub trait Sockets: Any + Send + Sync {
    /// Defines `wasi:sockets/types` and `wasi:sockets/ip-name-lookup` in `linker`, the linker of
    /// an instance whose component has the grant. Each function reaches the instance's resources,
    /// and this value, through [`State::sockets`].
    ///
    /// # Errors
    ///
    /// Returns wasmtime's error if an interface cannot be defined.
    fn add_to_linker(&self, linker: &mut Linker<State>) -> wasmtime::Result<()>;
}

/// The host's sockets: wasmtime-wasi's, over the system's resolver and TCP.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemSockets;

impl Sockets for SystemSockets {
    fn add_to_linker(&self, linker: &mut Linker<State>) -> wasmtime::Result<()> {
        wasmtime_wasi::p3::sockets::add_to_linker(linker)
    }
}

/// What a [`Sockets`]' functions reach of an instance's store: the table of its resources, and
/// the [`Sockets`] the kernel was given, which a function downcasts to its own type.
pub struct SocketsView<'a> {
    /// The instance's resources, which hold its sockets.
    pub table: &'a mut ResourceTable,
    /// The kernel's [`Sockets`].
    pub sockets: &'a dyn Sockets,
}

impl fmt::Debug for SocketsView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocketsView").finish_non_exhaustive()
    }
}

/// Defines `wasi:sockets` in `linker` for an instance of a component that has the `sockets`
/// grant if `granted`: through `sockets`. Otherwise defines it through wasmtime-wasi, whose
/// every use the instance's WASI context refuses.
///
/// # Errors
///
/// Returns wasmtime's error if an interface cannot be defined.
pub(crate) fn add_to_linker(
    linker: &mut Linker<State>,
    sockets: &dyn Sockets,
    granted: bool,
) -> wasmtime::Result<()> {
    if granted {
        sockets.add_to_linker(linker)
    } else {
        SystemSockets.add_to_linker(linker)
    }
}
