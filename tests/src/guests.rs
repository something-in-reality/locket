//! The interfaces of the test guests: for each guest whose interfaces the tests call, the types
//! that wit-bindgen generates from its WIT, as for `schema`'s own, and a request for each
//! function of its own interfaces, which the crate's build script generates as `schema`'s does.
//! `bind` of `test:probe/probe` is [`probe::Bind`], and `error-code` of `wasi:sockets/types` is
//! [`probe::bindings::wasi::sockets::types::ErrorCode`]. The types that carry an IPv6 address, a
//! tuple longer than `postcard_schema` describes, derive only wit-bindgen's own traits.
//!
//! The guests are in `tests/guests/*`: `probe` tries each import that a grant controls; `prover`
//! and `site` link and stream; `run` exports `wasi:cli/run`; and `web` exports
//! `wasi:http/handler`.

/// Declares the module `$guest` for the guest of that name: wit-bindgen's types of its WIT, in
/// `bindings`, for a world that imports `$interface`, and the requests of its own interfaces.
macro_rules! guest {
    ($(#[$doc:meta])* $guest:ident, $path:literal, $world:literal, $interface:literal) => {
        $(#[$doc])*
        pub mod $guest {
            /// The types of the guest's WIT, as wit-bindgen generates them.
            #[allow(
                missing_docs,
                missing_debug_implementations,
                unreachable_pub,
                unsafe_code,
                clippy::all,
                clippy::pedantic,
                reason = "wit-bindgen generates the items and documents what the WIT documents"
            )]
            pub mod bindings {
                wit_bindgen::generate!({
                    path: $path,
                    inline: $interface,
                    world: $world,
                    additional_derives: [
                        serde::Serialize,
                        serde::Deserialize,
                        postcard_schema::Schema,
                        PartialEq,
                        Eq,
                    ],
                    additional_derives_ignore: ["ip-address", "ip-socket-address", "ipv6-socket-address"],
                    generate_all,
                });
            }

            include!(concat!(env!("OUT_DIR"), "/", stringify!($guest), ".rs"));
        }
    };
}

guest!(
    /// `test:probe/probe`, which tries each import that a grant controls.
    probe,
    "guests/probe/wit",
    "local:probe/types",
    "package local:probe; world types { import test:probe/probe@1.0.0; }"
);

guest!(
    /// `verify:prover/prover`, which proves a workload over a stream.
    prover,
    "guests/prover/wit",
    "local:prover/types",
    "package local:prover; world types { import verify:prover/prover@1.0.0; }"
);
