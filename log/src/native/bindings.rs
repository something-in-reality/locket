//! `locket:keyvalue` and `locket:messaging` as wasmtime's bindgen generates them: the interfaces
//! `log` serves beside those whose resources the kernel mints, `store` and `types`, which are the
//! kernel's ([`kernel::bindings`]).

#![allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    clippy::all,
    reason = "bindgen generates the items and documents what the WIT documents"
)]

wasmtime::component::bindgen!({
    path: ["../locket/wit/keyvalue", "../locket/wit/messaging"],
    inline: "
        package local:log;

        world served {
            import locket:keyvalue/atomics@0.1.0;
            import locket:keyvalue/batch@0.1.0;
            import locket:messaging/producer@0.1.0;
        }
    ",
    imports: { default: trappable },
    with: {
        "locket:keyvalue/store": kernel::bindings::keyvalue::store,
        "locket:messaging/types": kernel::bindings::messaging::types,
        "locket:keyvalue/atomics.cas": crate::native::keyvalue::Cas,
    },
});
