//! The types of `locket:component` and `locket:proc` as wasmtime's bindgen generates them, and
//! the conversions between the `error` of `locket:component/types` and [`locket::Error`].

#[allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    dead_code,
    clippy::all
)]
mod generated {
    wasmtime::component::bindgen!({
        path: ["../locket/wit/component.wit", "../locket/wit/proc.wit"],
        inline: "
            package local:kernel;

            world kernel {
                import locket:proc/proc@1.0.0;
            }
        ",
        imports: { default: store | trappable },
    });
}

pub(crate) use generated::locket::component::types::Error;
pub(crate) use generated::locket::proc::proc::Command;

impl From<locket::Error> for Error {
    fn from(error: locket::Error) -> Error {
        match error {
            locket::Error::Retry(reason) => Error::Retry(reason),
            locket::Error::Reject(reason) => Error::Reject(reason),
        }
    }
}

impl From<Error> for locket::Error {
    fn from(error: Error) -> locket::Error {
        match error {
            Error::Retry(reason) => locket::Error::Retry(reason),
            Error::Reject(reason) => locket::Error::Reject(reason),
        }
    }
}
