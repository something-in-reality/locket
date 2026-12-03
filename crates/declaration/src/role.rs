//! The roles a locket's file states in `[roles]`, each defined once: what it does, what it
//! requires of a host and of the locket, what it enables and when it is needed. A host the role
//! does not admit is refused naming the role, with its definition as the refusal's help.
//!
//! `store` and `builder` reach the log as [`protocol::Roles`] in each `Declaration`. `gateway`
//! lives in the locket's file alone and reaches its host through that host's closure
//! ([`protocol::process::Gateway`]), so no record or wire changes with it. Once the relay or
//! outbound traffic need the gateway's hosts in the log, they enter [`protocol::Topology`] over
//! two releases: one that reads the new `Declaration` version and still writes the old, then one
//! that writes the new.

use std::fmt::{self, Display};

use crate::host::{Class, Machine};

/// A role, by its key in `[roles]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// `store`: the object store, and on its first host the log.
    Store,
    /// `builder`: the builds of the NixOS hosts' systems.
    Builder,
    /// `gateway`: the locket's public edge, HTTPS in to apps.
    Gateway,
}

/// What a role is, in words: what it does, what it requires of a host and of the locket, what it
/// enables, and when it is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Definition {
    /// What a host of the role does.
    pub does: &'static str,
    /// What the role requires of a host.
    pub host: &'static str,
    /// What the role requires of the locket.
    pub locket: &'static str,
    /// What holding the role enables on its host and in the accounts.
    pub enables: &'static str,
    /// When the locket needs a host of the role.
    pub needed: &'static str,
}

impl Role {
    /// Every role, in the order a locket's file states them.
    pub const ALL: [Role; 3] = [Role::Store, Role::Builder, Role::Gateway];

    /// Returns the role's definition.
    #[must_use]
    pub fn definition(self) -> Definition {
        match self {
            Role::Store => Definition {
                does: "holds the object store, which keeps the systems' closures, and on its \
                       first host the log",
                host: "any host, a Mac among them",
                locket: "one host at least",
                enables: "the log's endpoint on its first host, and the blob store on each",
                needed: "always",
            },
            Role::Builder => Definition {
                does: "builds the systems of the NixOS hosts of its platform, the first builder \
                       of a platform before the others",
                host: "a NixOS host; one on Google Cloud needs about 8 GB of memory to build \
                       locket",
                locket: "none; a NixOS host no builder of its platform builds boots its own \
                         image and builds its own system",
                enables: "the blob store, which holds what it builds",
                needed: "when a NixOS host is not to build its own system",
            },
            Role::Gateway => Definition {
                does: "terminates HTTPS for each app's `domain` with a certificate it obtains by \
                       ACME (TLS-ALPN-01) and forwards each request over iroh to a host that runs \
                       the app, and forwards each TCP connection to a listener's port to the \
                       listener's host, behind a PROXY protocol header",
                host: "a Google Cloud host, the one kind whose public address locket knows, \
                       with TCP ports 80, 443 and each listener's opened by no other module",
                locket: "one host at most, since a name has one address and TLS-ALPN-01 \
                         validates at whichever address it reaches; \
                         `accounts/cloudflare/<zone>.toml` for the zone of each app's `domain` \
                         and each listener's name; and no other host answering to a name or, \
                         on Google Cloud, opening a port but its endpoint's UDP port",
                enables: "TCP 80, 443 and each listener's port in the host's firewall and its \
                          cloud firewall rule, and an address record of each app's `domain` and \
                          each listener's name at the host",
                needed: "when a host runs an app that states a `domain`, or states \
                         `locket.listeners`",
            },
        }
    }

    /// Returns whether a host of `class` on `machine` may hold the role.
    #[must_use]
    pub fn admits(self, class: Class, machine: &Machine) -> bool {
        match self {
            Role::Store => true,
            Role::Builder => class == Class::Nixos,
            Role::Gateway => matches!(machine, Machine::Cloud(_)),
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
    /// Writes the role's key in `[roles]`: `store`, `builder` or `gateway`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Role::Store => "store",
            Role::Builder => "builder",
            Role::Gateway => "gateway",
        })
    }
}

impl Display for Definition {
    /// Writes the definition as one line: `does …; a host of it is …; the locket needs …; it
    /// enables …; needed …`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Definition {
            does,
            host,
            locket,
            enables,
            needed,
        } = self;
        write!(
            f,
            "{does}; a host of it is {host}; the locket needs {locket}; it enables {enables}; \
             needed {needed}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each role is defined once, and admits the hosts its definition names: a Mac holds `store`
    // and not `builder`, and only a cloud host holds `gateway`.
    #[test]
    fn each_role_admits_what_its_definition_names() {
        let names = Role::ALL.map(|role| role.to_string());
        assert_eq!(names, ["store", "builder", "gateway"]);
        let mac = Machine::Own(nix::Platform::Aarch64Darwin);
        let own = Machine::Own(nix::Platform::X86_64Linux);
        assert!(Role::Store.admits(Class::Darwin, &mac) && Role::Store.admits(Class::Nixos, &own));
        assert!(Role::Builder.admits(Class::Nixos, &own));
        assert!(!Role::Builder.admits(Class::Darwin, &mac));
        assert!(!Role::Gateway.admits(Class::Nixos, &own));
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
