//! A host of the plug: a [`Kernel`] that runs each component as one long-lived instance, links
//! each import of a package's `ask` to the instance that exports its `answer`, naming the caller,
//! and asks between kernels on [`wire::ALPN`]. [`check`] holds a component to its world, and
//! [`carried`] reads the types a built component carries, with their schema hashes.

mod carried;
mod check;
mod kernel;
pub mod wire;

pub use carried::{Carried, carried};
pub use check::{Unstated, check};
pub use kernel::{Kernel, State};

/// `locket:plug/types`, as wasmtime's bindgen generates it.
pub mod plug {
    mod bindings {
        wasmtime::component::bindgen!({
            path: "../locket/plug.wit",
            world: "locket:plug/plug",
            additional_derives: [serde::Serialize, serde::Deserialize, PartialEq, Eq],
        });
    }

    pub use bindings::locket::plug::types::*;
}

/// Returns `name`'s package identity and interface: `ns:pkg@major` and `iface` for
/// `ns:pkg/iface@major.minor.patch`.
pub(crate) fn split(name: &str) -> Option<(String, &str)> {
    let (package, rest) = name.split_once('/')?;
    let (interface, version) = rest.split_once('@')?;
    let major = version.split('.').next()?;
    Some((format!("{package}@{major}"), interface))
}
