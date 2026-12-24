//! Why a kernel does not deliver or answer a request, and the admission of one.

use identity::EndpointId;
use schema::declaration::{self, Declaration, Envelope, Signer, Unopened, held};
use schema::kernel::State;
use schema::{Caller, Interface, Name, Transient};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Refused {
    #[error("kernel stopped")]
    Stopped,
    #[error("no declaration")]
    Undeclared,
    #[error("the database returned no file")]
    Streamless,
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
    #[error("`{0}` does not run here")]
    Absent(Name),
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
    #[error("failed to open the sealed file")]
    File(#[source] identity::Error),
    #[error("failed to open the files' key")]
    FilesKey(#[source] identity::Error),
    #[error("failed to open item `{item}`")]
    Sealed {
        item: String,
        #[source]
        source: identity::Error,
    },
    #[error("no `relay` configured to issue tokens")]
    Unissued,
}

impl Refused {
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
    /// Returns whether the refusal passes once a host is reached, a declaration arrives or an
    /// instance runs. Every other is the declaration's, which only a new deploy changes, or the
    /// request's own.
    fn is_transient(&self) -> bool {
        match self {
            Refused::Unreached { source, .. } => source.is_transient(),
            Refused::Stopped
            | Refused::Undeclared
            | Refused::Streamless
            | Refused::Stranger(_)
            | Refused::Unready { .. }
            | Refused::Busy(_) => true,
            _ => false,
        }
    }
}

fn why(state: &State) -> String {
    match state {
        State::Running => String::from("its instance ended"),
        State::Loading => String::from("loading"),
        State::Missing { file } => format!("`{file}` is not on the host"),
        State::Restarting(ended) | State::Replacing(Some(ended)) => ended.to_string(),
        State::Replacing(None) => String::from("replacing"),
        State::Failed(reason) => reason.clone(),
    }
}

/// Admits a call by `declaration`. What the holder of the locket's key may call needs none.
pub(crate) fn admit(
    declaration: Option<&Declaration>,
    caller: &Caller,
    target: &Name,
    interface: &Interface,
) -> Result<(), Refused> {
    if *caller == Caller::Holder && held(interface) {
        return Ok(());
    }
    let declaration = declaration.ok_or(Refused::Undeclared)?;
    let admitted = declaration.admits(caller, target, interface);
    admitted.map_err(|refused| Refused::Denied {
        caller: caller.clone(),
        refused,
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::interface::{database, programs};
    use schema::native::{DATABASE, UNSAFE};

    use super::*;

    #[test]
    fn the_lockets_key_logs_in_to_a_host_with_no_declaration_and_calls_nothing_else() {
        let login = admit(None, &Caller::Holder, &UNSAFE, &programs::LOGIN);
        assert_matches!(login, Ok(()));
        let read = admit(None, &Caller::Holder, &DATABASE, &database::READ);
        assert_matches!(read, Err(Refused::Undeclared));
    }
}
