//! [`Refused`]: why a kernel does not deliver or answer a request, and the admission of one
//! ([`admit`]).

use identity::EndpointId;
use schema::connection;
use schema::declaration::{Declaration, Envelope, Signer, Unopened};
use schema::kernel::State;
use schema::wire::Sender;
use schema::{Caller, Interface, Name, Transient, UserName};

/// Why a kernel does not deliver or answer a request: a decision of its admission or of its
/// routing by the declaration it applies, the state of the kernel or of the target's
/// instance, or the request itself. A request returns it as [`schema::Error`], `retry` where
/// [`Transient::is_transient`] says so.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refused {
    /// The kernel has stopped, and delivers nothing again.
    #[error("kernel stopped")]
    Stopped,
    /// The kernel has no declaration yet.
    #[error("no declaration")]
    Undeclared,
    /// The database answered a request for a file without its bytes.
    #[error("the database returned no file")]
    Streamless,
    /// The sending peer is not a member of the locket that the kernel's declaration describes.
    #[error("`{0}` is not a member")]
    Stranger(EndpointId),
    /// The operator's kernel sends a request of a user, and the operator's site has none.
    #[error("the operator's site has no user `{0}`")]
    Userless(UserName),
    /// The declaration does not connect the caller for the call.
    #[error("permission denied to {caller}")]
    Denied {
        /// The caller.
        caller: Caller,
        /// What the caller has no connection for.
        #[source]
        refused: Box<connection::Refused>,
    },
    /// The import is connected to no component, or to several.
    #[error("`{interface}` of `{sender}` is not connected to one component")]
    Unconnected {
        /// The component or the user that calls it.
        sender: Sender,
        /// The import.
        interface: Interface,
    },
    /// No host runs the component.
    #[error("no host runs `{0}`")]
    Unplaced(Name),
    /// The declaration has no host of the name.
    #[error("no host `{0}`")]
    Unknown(Name),
    /// A request of a component to its own instance names no host as its first value.
    #[error("the request names no host")]
    Unnamed,
    /// A request of a component to its own instance names a host the component does not run on.
    #[error("`{component}` does not run on `{host}`")]
    Elsewhere {
        /// The component.
        component: Name,
        /// The host the request names.
        host: Name,
    },
    /// The kernel does not run the target.
    #[error("`{0}` does not run here")]
    Absent(Name),
    /// The kernel runs the target, but no instance of it answers: it is loading, restarting or
    /// not registered, or its instance ended before it answered.
    #[error("`{component}` is not running: {}", why(.state))]
    Unready {
        /// The target.
        component: Name,
        /// The target's state.
        state: State,
    },
    /// The target's instance has not yet taken as many requests as its queue keeps: it is
    /// loading, or has stalled.
    #[error("`{0}` is busy")]
    Busy(Name),
    /// The target has no such function.
    #[error("`{component}` has no function `{interface}/{function}`")]
    Unhandled {
        /// The target.
        component: Name,
        /// The interface of the request.
        interface: Interface,
        /// The function of the request.
        function: String,
    },
    /// A declaration handed to the kernel does not open.
    #[error("invalid declaration")]
    Invalid(#[source] Unopened),
    /// The caller is no user of the kernel's own host, whose kernel signs for its users alone.
    #[error("`{0}` is not a user of this host")]
    Foreign(Caller),
    /// The declaration was not made from the newest one, as another was deployed since.
    #[error("overtaken by declaration {serial}{}", by(.signer.as_ref()))]
    Overtaken {
        /// The serial of the newest declaration.
        serial: u64,
        /// Who deployed it, if not the holder of the locket's key.
        signer: Option<Signer>,
    },
    /// An item sealed to the component does not open under its site's seed.
    #[error("failed to open item `{item}`")]
    Sealed {
        /// The item's name.
        item: String,
        /// Why it does not open.
        #[source]
        source: identity::Error,
    },
    /// The locket configures no relay, so the kernel issues no tokens.
    #[error("no `relay` configured to issue tokens")]
    Unissued,
}

impl Refused {
    /// Returns the refusal of a declaration that was not made from `newest`.
    pub(crate) fn overtaken(newest: &Envelope) -> Refused {
        Refused::Overtaken {
            serial: newest.serial,
            signer: newest.signer.clone(),
        }
    }
}

/// Returns ` by ` and `signer`, if there is one.
fn by(signer: Option<&Signer>) -> String {
    signer.map_or_else(String::new, |signer| format!(" by {signer}"))
}

impl Transient for Refused {
    /// Returns whether the request may be delivered later: once the kernel has a declaration,
    /// once the declaration lists the peer's host, once a kernel runs again, or once the target's
    /// instance is running and takes its requests. Every other refusal is the declaration's,
    /// which only a new deploy changes, or the request's own.
    fn is_transient(&self) -> bool {
        matches!(
            self,
            Refused::Stopped
                | Refused::Undeclared
                | Refused::Streamless
                | Refused::Stranger(_)
                | Refused::Unready { .. }
                | Refused::Busy(_)
        )
    }
}

/// Returns a short description of why a component in `state` is not serving.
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

/// Admits a call by `caller` of `interface` of `target`, with `name` as its first argument if
/// that is a string, by `declaration`, the one the kernel applies: the operator's, the command's,
/// always, and a component's, at any site, as the declaration connects it
/// ([`Declaration::admits`]).
///
/// # Errors
///
/// Returns [`Refused::Undeclared`] for a component's call where the kernel has no declaration, and
/// [`Refused::Denied`] for one that the declaration does not connect.
pub(crate) fn admit(
    declaration: Option<&Declaration>,
    caller: &Caller,
    target: &Name,
    interface: &Interface,
    name: Option<&str>,
) -> Result<(), Refused> {
    if *caller == Caller::Operator {
        return Ok(());
    }
    let declaration = declaration.ok_or(Refused::Undeclared)?;
    let admitted = declaration.admits(caller, target, interface, name);
    admitted.map_err(|refused| Refused::Denied {
        caller: caller.clone(),
        refused: Box::new(refused),
    })
}

/// Returns the first argument of a call whose arguments are encoded as `value`, if it is a string:
/// the name that a connection limits. The connection of an interface whose functions take another
/// type first is for every name, so what is read from their arguments does not matter.
pub(crate) fn name(value: &[u8]) -> Option<&str> {
    let taken = postcard::take_from_bytes::<&str>(value);
    taken.ok().map(|(name, _)| name)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::database::{Next, Start};
    use schema::interface::database::READ;
    use schema::kernel::Ended;
    use schema::native::{DATABASE as DATABASE_COMPONENT, KERNEL};
    use schema::test::{CLOUD, SITE, declaration};
    use schema::{Placement, Site};

    use super::*;

    /// Returns the caller of `component` on `cloud`.
    fn on_cloud(component: Name) -> Caller {
        Caller::Component(Placement {
            component,
            site: Site::Host(CLOUD),
        })
    }

    #[test]
    fn the_operator_is_admitted_with_no_declaration() {
        let database = DATABASE_COMPONENT;
        let admitted = admit(None, &Caller::Operator, &database, &READ, None);
        assert_matches!(admitted, Ok(()));
    }

    #[test]
    fn a_component_is_refused_for_now_until_its_kernel_has_a_declaration() {
        let kernel = on_cloud(KERNEL);
        let database = DATABASE_COMPONENT;
        let refused = admit(None, &kernel, &database, &READ, None);
        assert_matches!(&refused, Err(Refused::Undeclared));
        assert!(refused.is_err_and(|refused| refused.is_transient()));
    }

    #[test]
    fn a_stopped_kernel_refuses_for_now() {
        assert!(Refused::Stopped.is_transient());
        let refused = schema::Error::from(Refused::Stopped);
        assert_eq!(refused, schema::Error::Retry("kernel stopped".to_owned()));
    }

    #[test]
    fn a_target_whose_instance_is_not_running_is_refused_for_now() {
        for state in [
            State::Loading,
            State::Running,
            State::Restarting(Ended::Native),
            State::Replacing(None),
        ] {
            let unready = Refused::Unready {
                component: SITE,
                state,
            };
            assert!(unready.is_transient(), "{unready}");
        }
        let loading = Refused::Unready {
            component: SITE,
            state: State::Loading,
        };
        let refused = schema::Error::from(loading);
        assert_eq!(
            refused,
            schema::Error::Retry("`site` is not running: loading".to_owned())
        );
    }

    #[test]
    fn a_target_that_does_not_run_here_is_refused_for_good() {
        let absent = Refused::Absent(SITE);
        assert!(!absent.is_transient());
        let refused = schema::Error::from(absent);
        assert_eq!(
            refused,
            schema::Error::Reject("`site` does not run here".to_owned())
        );
    }

    #[test]
    fn a_request_the_kernel_cannot_answer_is_refused_for_good() {
        let refusals = [
            Refused::Unhandled {
                component: KERNEL,
                interface: READ,
                function: "truncate".to_owned(),
            },
            Refused::Unissued,
        ];
        for refused in refusals {
            assert!(!refused.is_transient(), "{refused}");
        }
    }

    #[test]
    fn a_component_is_admitted_for_the_first_argument_of_its_call_alone() {
        let declaration = declaration();
        let kernel = on_cloud(KERNEL);
        let called = |target: &Name, topic: &str| {
            let next = Next {
                topic: topic.to_owned(),
                key: Some("locket.status.v1".to_owned()),
                start: Start::All,
            };
            let value = schema::encode(&next);
            admit(Some(&declaration), &kernel, target, &READ, name(&value))
        };
        let database = DATABASE_COMPONENT;
        assert_matches!(called(&database, "locket.status.v1"), Ok(()));
        let refused = called(&database, "locket.switch.v1").expect_err("not connected");
        assert_eq!(
            schema::Error::from(refused),
            schema::Error::Reject(
                "permission denied to component:kernel@cloud: `locket:database/read@3.0.0` is not \
                 connected to `database` for `locket.switch.v1`"
                    .to_owned()
            )
        );
        let refused = called(&SITE, "locket.status.v1");
        assert_matches!(&refused, Err(Refused::Denied { .. }));
        assert!(refused.is_err_and(|refused| !refused.is_transient()));
    }
}
