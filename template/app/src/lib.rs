//! The 012 app handler: the one function every app implements. runtimed hands each log event to
//! `handle` as a wasi:messaging message; returning Ok commits the offset, Err leaves it for redelivery.
//! Replace the body — the shape is the contract; `tests/replay` replays `tests/fixtures` through this
//! handler and asserts the transcript (050 §6: the transcript is the contract).

use std::sync::atomic::{AtomicU64, Ordering};

// `generate_all` binds the interfaces `incoming-handler` transitively `use`s (wasi:messaging/types —
// the host-owned `message` resource). Without it, wit-bindgen 0.46 refuses to guess.
wit_bindgen::generate!({
    path: "wit",
    world: "app",
    generate_all,
});

use exports::wasi::messaging::incoming_handler::{Error, Guest, Message};

/// Per-instance event count. A resident instance keeps it across events, so the seq proves reuse.
static SEEN: AtomicU64 = AtomicU64::new(0);

struct App;

impl Guest for App {
    fn handle(message: Message) -> Result<(), Error> {
        // The host owns the bytes and metadata; a real app decodes `data` (prost) and projects it.
        let seq = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
        let topic = message.topic().unwrap_or_default();
        // An untyped payload is unprojectable: Err leaves the offset uncommitted rather than
        // guessing — parking is honest, skipping corrupts (050 §3.4).
        let content_type = message
            .content_type()
            .ok_or_else(|| Error::Other("event carries no content-type".into()))?;
        let len = message.data().len();
        println!("[app] seq={seq} topic={topic} type={content_type} len={len}");
        Ok(())
    }
}

export!(App);
