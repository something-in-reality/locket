//! Functions on the interfaces a component imports and exports.

use schema::{Interface, interface};

/// The interfaces that the kernel serves itself rather than a route, besides every WASI interface:
/// those of `locket:key`, `locket:kernel/programs`, to an importer granted `unsafe`, and
/// `locket:kernel/apps`, each to an import of it at its version or an earlier compatible one.
const SERVED: [Interface; 5] = [
    interface::key::DERIVE,
    interface::key::OPEN,
    interface::key::TOKEN,
    interface::kernel::PROGRAMS,
    interface::kernel::APPS,
];

/// Returns whether the kernel serves `import` itself.
pub(crate) fn served(import: &Interface) -> bool {
    import.namespace() == "wasi" || SERVED.iter().any(|served| served.serves(import))
}

/// Returns whether `import` is an interface, at any version, of a WASI package that the kernel
/// provides to every component without a grant: `wasi:cli`, `wasi:clocks` and `wasi:random`. A
/// component's language runtime imports these in addition to its world, and they give no access
/// to anything outside the component.
pub(crate) fn ungranted(import: &Interface) -> bool {
    matches!(import.package(), "wasi:cli" | "wasi:clocks" | "wasi:random")
}
