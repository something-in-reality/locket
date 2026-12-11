//! The values and requests of the kernel's guests' interfaces, generated from their WIT by the
//! crate's build: each function of an interface of a guest's own package is a request, a
//! [`schema::native::Request`] of the function's parameters, and each record, variant and enum
//! the functions carry is a serde type of the same shape, in the module of its interface.
//! `test:probe/probe`'s `bind` is [`test::probe::probe::Bind`]; `wasi:sockets/types`'s
//! `error-code` is [`wasi::sockets::types::ErrorCode`].
//!
//! The guests are `kernel/guests/*`: `probe`, which tries each import a grant governs; `prover`
//! and `site`, which link and stream; `run`, a `wasi:cli/run`; and `web`, a `wasi:http/handler`.

#![allow(
    clippy::all,
    clippy::pedantic,
    rustdoc::broken_intra_doc_links,
    rustdoc::bare_urls,
    rustdoc::invalid_html_tags,
    unused_qualifications,
    reason = "the items and their docs are generated from the guests' WIT"
)]

include!(concat!(env!("OUT_DIR"), "/guests.rs"));
