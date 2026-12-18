//! Functions on the names of the interfaces a component imports and exports.

use schema::interface;

/// Returns whether `name` is the WASI interface `interface` at any version. For example,
/// `wasi:http/handler@0.3.0` is `wasi:http/handler`.
pub(crate) fn is(name: &str, interface: &str) -> bool {
    name.strip_prefix(interface)
        .is_some_and(|version| version.starts_with('@'))
}

/// The interfaces, each at any version, that the kernel serves itself rather than a route, besides
/// every WASI interface: `locket:kernel/identity`, `locket:kernel/proc`, to an importer granted
/// `unsafe`, and `locket:kernel/apps`.
const SERVED: [&str; 3] = [
    interface::kernel::IDENTITY,
    interface::kernel::PROC,
    interface::kernel::APPS,
];

/// Returns whether the kernel serves `name`, an interface with its version, itself.
pub(crate) fn served(name: &str) -> bool {
    name.starts_with("wasi:") || SERVED.iter().any(|served| same(served, name))
}

/// Returns whether `name` and `other`, each an interface with its version, are one interface at
/// any versions.
pub(crate) fn same(name: &str, other: &str) -> bool {
    unversioned(name) == unversioned(other)
}

/// Returns `name`, an interface with its version, without its version.
fn unversioned(name: &str) -> &str {
    name.split_once('@').map_or(name, |(name, _)| name)
}

/// Returns whether `name` is an interface, at any version, of a WASI package that the kernel
/// provides to every component without a grant: `wasi:cli`, `wasi:clocks` and `wasi:random`. A
/// component's language runtime imports these in addition to its world, and they give no access
/// to anything outside the component.
pub(crate) fn ungranted(name: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| name.starts_with(package))
}
