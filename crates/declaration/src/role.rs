//! The roles a locket's file states in `[roles]`, each defined once: what it does, what it
//! requires of a host, and what it requires of the locket. A host the role does not admit is
//! refused naming the role, with its definition as the refusal's help.

use std::fmt::{self, Display};

use crate::host::Class;

/// A role, by its key in `[roles]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// `store`: the object store, and on its first host the log.
    Store,
    /// `builder`: the builds of the NixOS hosts' systems.
    Builder,
}

/// What a role is, in words: what it does, what it requires of a host, and what it requires of
/// the locket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Definition {
    /// What a host of the role does.
    pub does: &'static str,
    /// What the role requires of a host.
    pub host: &'static str,
    /// What the role requires of the locket.
    pub locket: &'static str,
}

impl Role {
    /// Every role, in the order a locket's file states them.
    pub const ALL: [Role; 2] = [Role::Store, Role::Builder];

    /// Returns the role's definition.
    #[must_use]
    pub fn definition(self) -> Definition {
        match self {
            Role::Store => Definition {
                does: "holds the object store, which keeps the systems' closures, and on its \
                       first host the log",
                host: "any host, a Mac among them",
                locket: "one host at least",
            },
            Role::Builder => Definition {
                does: "builds the systems of the NixOS hosts of its platform, the first builder \
                       of a platform before the others",
                host: "a NixOS host; one on Google Cloud needs about 8 GB of memory to build \
                       locket",
                locket: "none; a NixOS host no builder of its platform builds boots its own \
                         image and builds its own system",
            },
        }
    }

    /// Returns whether a host of `class` may hold the role.
    #[must_use]
    pub fn admits(self, class: Class) -> bool {
        match self {
            Role::Store => true,
            Role::Builder => class == Class::Nixos,
        }
    }
}

impl From<protocol::Role> for Role {
    /// Returns the role a locket's file states `role` by: the log and the object store are
    /// `store`.
    fn from(role: protocol::Role) -> Role {
        match role {
            protocol::Role::Log | protocol::Role::Object => Role::Store,
            protocol::Role::Builder => Role::Builder,
        }
    }
}

impl Display for Role {
    /// Writes the role's key in `[roles]`: `store` or `builder`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Role::Store => "store",
            Role::Builder => "builder",
        })
    }
}

impl Display for Definition {
    /// Writes the definition as one line: `does …; a host is …; the locket needs …`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Definition { does, host, locket } = self;
        write!(
            f,
            "{does}; a host of it is {host}; the locket needs {locket}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each role is defined once, and admits the hosts its definition names: a Mac holds `store`
    // and not `builder`.
    #[test]
    fn each_role_admits_what_its_definition_names() {
        assert_eq!(Role::ALL.map(|role| role.to_string()), ["store", "builder"]);
        assert!(Role::Store.admits(Class::Darwin) && Role::Store.admits(Class::Nixos));
        assert!(Role::Builder.admits(Class::Nixos) && !Role::Builder.admits(Class::Darwin));
        assert_eq!(Role::from(protocol::Role::Object), Role::Store);
        assert_eq!(Role::from(protocol::Role::Log), Role::Store);
        assert!(
            Role::Builder
                .definition()
                .to_string()
                .contains("a host of it is a NixOS host")
        );
    }
}
