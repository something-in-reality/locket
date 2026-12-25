//! Why a kernel does not deliver or answer a request, and the admission of one.

use identity::EndpointId;
use schema::declaration::{self, Envelope, Signer, Unopened};
use schema::kernel::State;
use schema::wire::Head;
use schema::{Caller, Interface, Name, Transient};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Refused {
    #[error("kernel stopped")]
    Stopped,
    #[error("no declaration")]
    Undeclared,
    #[error("`{0}` is not a member")]
    Stranger(EndpointId),
    #[error("permission denied to {caller}")]
    Denied {
        caller: Caller,
        #[source]
        refused: declaration::Refused,
    },
    #[error("no one component exports `{0}`")]
    Unanswered(Interface),
    #[error("no host runs `{0}`")]
    Unplaced(Name),
    #[error("no app has the hostname `{0}`")]
    Unserved(String),
    #[error("no host `{0}`")]
    Unknown(Name),
    #[error("failed to reach `{host}`")]
    Unreached {
        host: Name,
        #[source]
        source: net::Error,
    },
    #[error("the request names no host")]
    Unnamed,
    #[error("`{component}` does not run on `{host}`")]
    Elsewhere { component: Name, host: Name },
    /// The declaration places it on the host, whose system does not have it yet.
    #[error("`{0}` is not in the host's system yet")]
    Uninstalled(Name),
    #[error("`{component}` is not running: {}", why(.state))]
    Unready { component: Name, state: State },
    #[error("`{0}` is busy")]
    Busy(Name),
    #[error("`{component}` has no function `{interface}/{function}`")]
    Unhandled {
        component: Name,
        interface: Interface,
        function: String,
    },
    #[error("invalid declaration")]
    Invalid(#[source] Unopened),
    #[error("`{0}` is not a user of this host")]
    Foreign(Caller),
    #[error("overtaken by declaration {serial}{}", by(.signer.as_ref()))]
    Overtaken { serial: u64, signer: Option<Signer> },
    #[error("failed to open what is sealed")]
    Sealed(#[source] seal::Error),
    #[error("failed to open the secret `{name}`")]
    Secret {
        name: String,
        #[source]
        source: seal::Error,
    },
    #[error("the {what} holds the secret `{secret}` of `{component}`")]
    Holds {
        what: &'static str,
        component: Name,
        secret: String,
    },
}

impl Refused {
    /// Returns the refusal of `request`, which its target has no function for.
    pub(crate) fn unhandled(request: Head) -> Refused {
        Refused::Unhandled {
            component: request.target,
            interface: request.interface,
            function: request.function,
        }
    }

    pub(crate) fn holds(what: &'static str, component: &Name, secret: String) -> Refused {
        Refused::Holds {
            what,
            component: component.clone(),
            secret,
        }
    }

    pub(crate) fn overtaken(newest: &Envelope) -> Refused {
        Refused::Overtaken {
            serial: newest.serial,
            signer: newest.signer.clone(),
        }
    }
}

fn by(signer: Option<&Signer>) -> String {
    signer.map_or_else(String::new, |signer| format!(" by {signer}"))
}

impl Transient for Refused {
    /// Returns whether the refusal passes once a host is reached or switched, a declaration arrives
    /// or an instance runs. Every other is the declaration's, which only a new deploy changes, or the
    /// request's own.
    fn is_transient(&self) -> bool {
        match self {
            Refused::Unreached { source, .. } => source.is_transient(),
            Refused::Stopped
            | Refused::Undeclared
            | Refused::Stranger(_)
            | Refused::Uninstalled(_)
            | Refused::Unready { .. }
            | Refused::Busy(_) => true,
            _ => false,
        }
    }
}

fn why(state: &State) -> String {
    match state {
        State::Running => String::from("its instance ended"),
        State::Loading | State::Unknown => String::from("loading"),
        State::Restarting { why: ended } | State::Replacing { why: Some(ended) } => ended.clone(),
        State::Replacing { why: None } => String::from("replacing"),
    }
}
