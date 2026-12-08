//! `locket:keyvalue` and `locket:messaging` as wasmtime's bindgen generates them: the imports
//! `log` serves, and the exports it calls to deliver events.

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
            import locket:keyvalue/store@0.1.0;
            import locket:keyvalue/atomics@0.1.0;
            import locket:keyvalue/batch@0.1.0;
            import locket:messaging/producer@0.1.0;
            export locket:keyvalue/watcher@0.1.0;
            export locket:messaging/incoming-handler@0.1.0;
        }
    ",
    imports: { default: trappable },
    with: {
        "locket:keyvalue/store.bucket": crate::native::keyvalue::Bucket,
        "locket:keyvalue/atomics.cas": crate::native::keyvalue::Cas,
        "locket:messaging/types.client": crate::native::messaging::Client,
        "locket:messaging/types.message": crate::native::messaging::Message,
    },
});
