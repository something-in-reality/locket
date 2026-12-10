//! `locket:keyvalue` as wasmtime's bindgen generates it: the interfaces `log` serves to an
//! importer, and the export it calls of a watcher.

#![allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    dead_code,
    clippy::all,
    reason = "bindgen generates the items and documents what the WIT documents"
)]

wasmtime::component::bindgen!({
    path: ["../locket/wit/keyvalue"],
    inline: "
        package local:log;

        world served {
            import locket:keyvalue/store@0.1.0;
            import locket:keyvalue/atomics@0.1.0;
            import locket:keyvalue/batch@0.1.0;
            export locket:keyvalue/watcher@0.1.0;
        }
    ",
    imports: { default: trappable },
    with: {
        "locket:keyvalue/store.bucket": crate::native::Bucket,
        "locket:keyvalue/atomics.cas": crate::native::keyvalue::Cas,
    },
});
