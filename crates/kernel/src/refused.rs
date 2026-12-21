//! [`Refused`]: why a kernel does not deliver or answer a request, and the admission of one
//! ([`admit`]).

use identity::EndpointId;
use schema::declaration::{Declaration, Unopened};
use schema::kernel::State;
use schema::{Interface, Name, Principal, Transient};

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
    /// The sending peer is not a member of the locket that the kernel's declaration describes.
    #[error("`{0}` is not a member")]
    Stranger(EndpointId),
    /// The declaration routes no request for the interface from the principal to the target.
    #[error("permission denied: {principal} cannot send `{interface}` to `{target}`")]
    Denied {
        /// The sender.
        principal: Principal,
        /// The interface of the request.
        interface: Interface,
        /// The component it is sent to.
        target: Name,
    },
    /// No single component serves the import.
    #[error("no route for `{interface}` from `{sender}`")]
    Unrouted {
        /// The importing component.
        sender: Name,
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
    /// A declaration handed to the kernel does not open under the locket's key.
    #[error("invalid declaration")]
    Invalid(#[source] Unopened),
    /// A declaration handed to the kernel has a serial that is not above the newest one it
    /// stores.
    #[error("the declaration's serial {serial} is not above the one stored, {stored}")]
    Older {
        /// The serial of the declaration handed over.
        serial: u64,
        /// The serial of the newest declaration the kernel stores.
        stored: u64,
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

/// Admits a request for `interface` from `principal` to `target`, by `declaration`, the one the
/// kernel applies: the operator's, the command's, always, and a component's, at any site, along a
/// route of the declaration ([`Declaration::admits`]).
///
/// # Errors
///
/// Returns [`Refused::Undeclared`] for a component's request where the kernel has no
/// declaration, and [`Refused::Denied`] for one that the declaration routes nowhere.
pub(crate) fn admit(
    declaration: Option<&Declaration>,
    principal: &Principal,
    target: &Name,
    interface: &Interface,
) -> Result<(), Refused> {
    if *principal == Principal::Operator {
        return Ok(());
    }
    let declaration = declaration.ok_or(Refused::Undeclared)?;
    if declaration.admits(principal, target, interface) {
        return Ok(());
    }
    Err(Refused::Denied {
        principal: principal.clone(),
        interface: interface.clone(),
        target: target.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::interface::database::DATABASE;
    use schema::kernel::Ended;
    use schema::native::{DATABASE as DATABASE_COMPONENT, KERNEL};
    use schema::test::{CLOUD, SITE, declaration};
    use schema::{Placement, Site};

    use super::*;

    /// Returns the principal of `component` on `cloud`.
    fn on_cloud(component: Name) -> Principal {
        Principal::Component(Placement {
            component,
            site: Site::Host(CLOUD),
        })
    }

    #[test]
    fn the_operator_is_admitted_with_no_declaration() {
        let database = DATABASE_COMPONENT;
        let admitted = admit(None, &Principal::Operator, &database, &DATABASE);
        assert_matches!(admitted, Ok(()));
    }

    #[test]
    fn a_component_is_refused_for_now_until_its_kernel_has_a_declaration() {
        let kernel = on_cloud(KERNEL);
        let database = DATABASE_COMPONENT;
        let refused = admit(None, &kernel, &database, &DATABASE);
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
                interface: DATABASE,
                function: "append".to_owned(),
            },
            Refused::Older {
                serial: 1,
                stored: 2,
            },
            Refused::Unissued,
        ];
        for refused in refusals {
            assert!(!refused.is_transient(), "{refused}");
        }
    }

    #[test]
    fn a_component_is_admitted_along_a_route_alone() {
        let declaration = declaration();
        let kernel = on_cloud(KERNEL);
        let database = DATABASE_COMPONENT;
        assert_matches!(
            admit(Some(&declaration), &kernel, &database, &DATABASE),
            Ok(())
        );
        let refused = admit(Some(&declaration), &kernel, &SITE, &DATABASE);
        assert_matches!(&refused, Err(Refused::Denied { .. }));
        assert!(refused.is_err_and(|refused| !refused.is_transient()));
    }
}
