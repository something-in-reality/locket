//! Which interfaces the kernel answers itself.

use schema::{Interface, interface};

/// Besides every WASI interface. Each is answered at its version or an earlier compatible one.
const SERVED: [Interface; 4] = [
    interface::key::DERIVE,
    interface::key::OPEN,
    interface::key::TOKEN,
    interface::kernel::APPS,
];

pub(crate) fn served(import: &Interface) -> bool {
    import.namespace() == "wasi" || SERVED.iter().any(|served| served.serves(import))
}

/// Returns whether `import` is of a WASI package that every component gets, whatever its world
/// imports: a language's runtime imports them, and they reach nothing outside the component.
pub(crate) fn ambient(import: &Interface) -> bool {
    matches!(import.package(), "wasi:cli" | "wasi:clocks" | "wasi:random")
}
