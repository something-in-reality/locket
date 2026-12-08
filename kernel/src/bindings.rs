//! `locket:plug` and `locket:proc` as wasmtime's bindgen generates them, and the conversions
//! between the plug's types and the contract's.

#[allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    clippy::all
)]
mod generated {
    wasmtime::component::bindgen!({
        path: ["../locket/wit/plug.wit", "../locket/wit/proc.wit"],
        inline: "
            package local:kernel;

            world kernel {
                import locket:plug/types@1.0.0;
                import locket:proc/proc@1.0.0;
            }
        ",
        imports: { default: store | trappable },
    });
}

pub(crate) use generated::Kernel as Imports;
pub(crate) use generated::locket::plug::types::{Error, Host as TypesHost, Placement, Principal};
pub(crate) use generated::locket::proc::proc::{Command, Host as ProcHost, HostWithStore};

impl From<locket::Principal> for Principal {
    fn from(principal: locket::Principal) -> Principal {
        match principal {
            locket::Principal::Component(placement) => Principal::Component(Placement {
                component: placement.component,
                host: placement.host,
            }),
            locket::Principal::Host(host) => Principal::Host(host),
            locket::Principal::Operator => Principal::Operator,
            locket::Principal::Person(address) => Principal::Person(address),
            locket::Principal::Anonymous => Principal::Anonymous,
        }
    }
}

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
