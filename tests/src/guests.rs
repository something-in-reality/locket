//! Values and requests for the interfaces of the test guests, generated from their WIT by the
//! crate's build script.
//!
//! Each function in an interface of a guest's own package becomes a request: a
//! [`schema::native::Request`] whose fields are the function's parameters. Each record, variant
//! and enum used by those functions becomes a serde type of the same shape, in the module for its
//! interface. For example, `bind` in `test:probe/probe` is [`test::probe::probe::Bind`], and
//! `error-code` in `wasi:sockets/types` is [`wasi::sockets::types::ErrorCode`].
//!
//! The guests are in `tests/guests/*`: `probe` tries each import that a grant controls; `prover`
//! and `site` link and stream; `run` exports `wasi:cli/run`; and `web` exports
//! `wasi:http/handler`.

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
