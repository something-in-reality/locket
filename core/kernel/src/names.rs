//! Which interfaces the kernel answers itself.

use schema::{Interface, interface};

/// Besides every WASI interface. Each is answered at its version or an earlier compatible one.
const SERVED: [Interface; 3] = [
    interface::key::DERIVE,
    interface::key::OPEN,
    interface::key::TOKEN,
];

pub(crate) fn served(import: &Interface) -> bool {
    import.namespace() == "wasi" || SERVED.iter().any(|served| served.serves(import))
}

/// Returns whether `import` is of WASI and every component gets it, whatever its world imports, as it reaches
/// nothing outside the component: a package that a language's runtime imports, or the types with which the
/// functions of other interfaces are called.
pub(crate) fn ambient(import: &Interface) -> bool {
    matches!(import.package(), "wasi:cli" | "wasi:clocks" | "wasi:random")
        || [interface::http::TYPES, interface::filesystem::TYPES]
            .iter()
            .any(|types| types.eq_ignore_version(import))
}
