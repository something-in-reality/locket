//! The bindings of `locket:key`, which the kernel implements.

#[expect(
    dead_code,
    reason = "bindgen generates every item of the WIT, and the kernel uses some"
)]
mod generated {
    wasmtime::component::bindgen!({
        path: ["../locket/wit"],
        inline: "
            package local:kernel;

            world kernel {
                import locket:key/derive@3.0.0;
                import locket:key/open@3.0.0;
                import locket:key/token@3.0.0;
            }
        ",
        imports: { default: trappable },
        with: { "locket:kernel/types": crate::bindings::types },
        additional_derives: [PartialEq, Eq],
    });
}

pub(crate) use generated::locket::key;

/// The traits and the `add_to_linker` of `locket:kernel/types`, which the bindings of a world that
/// imports it name.
#[expect(
    dead_code,
    reason = "bindgen generates every item of the WIT, and the kernel uses its traits alone"
)]
mod linked {
    wasmtime::component::bindgen!({
        path: ["../locket/wit"],
        inline: "
            package local:types;

            world types {
                import locket:kernel/types@3.0.0;
            }
        ",
    });
}

/// `locket:kernel/types` as every bindgen of the kernel takes it: its `error` is [`schema::Error`]
/// itself.
#[expect(
    unreachable_pub,
    reason = "bindgen exports it from the modules it generates, which are public"
)]
pub mod types {
    pub use super::linked::locket::kernel::types::{Host, HostWithStore, add_to_linker};
    pub use schema::Error;
}
