//! The interfaces the kernel serves itself, as wasmtime's bindgen generates them:
//! `locket:component`'s `error`, `locket:proc`, and `locket:identity`.

#[allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    dead_code,
    clippy::all,
    reason = "bindgen generates the items and documents what the WIT documents"
)]
mod generated {
    wasmtime::component::bindgen!({
        path: [
            "../locket/wit/component.wit",
            "../locket/wit/proc.wit",
            "../locket/wit/identity.wit",
        ],
        inline: "
            package local:kernel;

            world kernel {
                import locket:proc/proc@1.0.0;
                import locket:identity/identity@1.0.0;
            }
        ",
        imports: { default: trappable },
        additional_derives: [PartialEq, Eq],
    });
}

pub(crate) use generated::locket::component;
pub(crate) use generated::locket::{identity, proc};

impl From<schema::Error> for component::types::Error {
    fn from(error: schema::Error) -> component::types::Error {
        match error {
            schema::Error::Retry(reason) => component::types::Error::Retry(reason),
            schema::Error::Reject(reason) => component::types::Error::Reject(reason),
        }
    }
}

impl From<component::types::Error> for schema::Error {
    fn from(error: component::types::Error) -> schema::Error {
        match error {
            component::types::Error::Retry(reason) => schema::Error::Retry(reason),
            component::types::Error::Reject(reason) => schema::Error::Reject(reason),
        }
    }
}
