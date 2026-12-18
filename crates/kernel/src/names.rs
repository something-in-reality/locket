//! Functions on the names of the WASI interfaces a component imports and exports.

/// Returns whether `name` is the WASI interface `interface` at any version. For example,
/// `wasi:http/handler@0.3.0` is `wasi:http/handler`.
pub(crate) fn is(name: &str, interface: &str) -> bool {
    name.strip_prefix(interface)
        .is_some_and(|version| version.starts_with('@'))
}

/// The interfaces, each at any version, that the kernel serves itself rather than a route: every
/// WASI interface; `locket:kernel/identity` and `locket:kernel/proc`, within the importer's grants; and
/// `locket:database`, through the one native component.
const SERVED: [&str; 4] = [
    "wasi:",
    "locket:kernel/identity@",
    "locket:kernel/proc@",
    "locket:database/database@",
];

/// Returns whether the kernel serves `name`, an interface with its version, itself.
pub(crate) fn served(name: &str) -> bool {
    SERVED.iter().any(|served| name.starts_with(served))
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
