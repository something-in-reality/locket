//! [`Refused`]: why a kernel does not deliver a request, and the admission of one ([`admit`]).

use identity::EndpointId;
use schema::declaration::Declaration;
use schema::{Name, Principal, Transient};

/// Why a kernel does not deliver a request: a decision of its admission or of its routing, made
/// from the declaration it applies. A request returns it as [`schema::Error`], `retry` where
/// [`Transient::is_transient`] says so.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refused {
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
        interface: String,
        /// The component it is sent to.
        target: Name,
    },
    /// No single component serves the import.
    #[error("no route for `{interface}` from `{sender}`")]
    Unrouted {
        /// The importing component.
        sender: Name,
        /// The import.
        interface: String,
    },
    /// No host runs the component.
    #[error("no host runs `{0}`")]
    Unplaced(String),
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
}

impl Transient for Refused {
    /// Returns whether the request may be delivered later: once the kernel has a declaration, or
    /// once the declaration lists the peer's host. Every other refusal is the declaration's,
    /// which only a new deploy changes.
    fn is_transient(&self) -> bool {
        matches!(self, Refused::Undeclared | Refused::Stranger(_))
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
    interface: &str,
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
        interface: interface.to_owned(),
        target: target.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::interface::database::DATABASE;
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
        let database = Name::from_static(DATABASE_COMPONENT);
        let admitted = admit(None, &Principal::Operator, &database, DATABASE);
        assert_matches!(admitted, Ok(()));
    }

    #[test]
    fn a_component_is_refused_for_now_until_its_kernel_has_a_declaration() {
        let kernel = on_cloud(Name::from_static(KERNEL));
        let database = Name::from_static(DATABASE_COMPONENT);
        let refused = admit(None, &kernel, &database, DATABASE);
        assert_matches!(&refused, Err(Refused::Undeclared));
        assert!(refused.is_err_and(|refused| refused.is_transient()));
    }

    #[test]
    fn a_component_is_admitted_along_a_route_alone() {
        let declaration = declaration();
        let kernel = on_cloud(Name::from_static(KERNEL));
        let database = Name::from_static(DATABASE_COMPONENT);
        assert_matches!(
            admit(Some(&declaration), &kernel, &database, DATABASE),
            Ok(())
        );
        let refused = admit(Some(&declaration), &kernel, &SITE, DATABASE);
        assert_matches!(&refused, Err(Refused::Denied { .. }));
        assert!(refused.is_err_and(|refused| !refused.is_transient()));
    }
}
