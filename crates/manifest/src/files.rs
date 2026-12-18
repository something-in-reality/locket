//! A locket's directory: its lockets as nix evaluates them and the names of the sealed files; and
//! the accounts a locket configures.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schema::Name;

use crate::{Error, Locket, SecretFile};

/// A locket's directory: each locket it declares, and each sealed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    /// Each locket, keyed by name.
    pub lockets: BTreeMap<Name, Locket>,
    /// Each sealed file.
    pub sealed: BTreeSet<SecretFile>,
}

/// A vendor's account: the vendor, the account's name, and where the vendor's provider runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Account {
    /// The vendor; its provider is the component with the same name.
    pub vendor: Name,
    /// The account's name.
    pub name: String,
    /// Where the provider runs.
    pub at: At,
}

/// Where an account's provider runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum At {
    /// In the operator's kernel, with the account's settings.
    Command {
        /// The options of `accounts.<vendor>.<account>`, as JSON.
        settings: String,
    },
    /// On a host of the locket.
    Host(Name),
}

impl Account {
    /// Returns the account as its provider receives it. An account of a host has empty settings.
    #[must_use]
    pub fn provided(&self) -> schema::provider::Account {
        let settings = match &self.at {
            At::Command { settings } => settings.clone(),
            At::Host(_) => String::new(),
        };
        schema::provider::Account {
            name: self.name.clone(),
            settings,
        }
    }

    /// Returns the host that runs the account's provider, or `None` for the operator's kernel.
    #[must_use]
    pub fn host(&self) -> Option<&Name> {
        match &self.at {
            At::Command { .. } => None,
            At::Host(host) => Some(host),
        }
    }
}

impl fmt::Display for Account {
    /// Writes the vendor and the account: `cloudflare example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.vendor, self.name)
    }
}

impl Files {
    /// The file of a locket.
    pub const LOCKET: &'static str = "locket.nix";

    /// The directory that contains the files of a chain's lockets.
    pub const CHAIN: &'static str = "chain";

    /// The directory that contains each vendor's sealed token.
    pub const ACCOUNTS: &'static str = "accounts";

    /// Returns the files of a locket's directory: `lockets`, as nix evaluates them, and `sealed`,
    /// the path of each sealed file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unaccounted`] for a machine whose account is neither an account of
    /// `accounts.<vendor>` nor a host of its locket, and [`Error::Grammar`] for a sealed file at
    /// a path where no sealed file belongs.
    pub fn new<'a>(
        lockets: BTreeMap<Name, Locket>,
        sealed: impl IntoIterator<Item = &'a str>,
    ) -> Result<Files, Error> {
        for locket in lockets.values() {
            let accounts = accounts(locket);
            for (host, configured) in &locket.hosts {
                if let Some(machine) = &configured.machine {
                    locket.account(&accounts, host, machine)?;
                }
            }
        }
        let sealed = sealed
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()?;
        Ok(Files { lockets, sealed })
    }

    /// Returns the locket `name`, or, if `name` is `None`, the only locket the files declare.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoLocket`] if the files declare no locket `name`, and
    /// [`Error::Several`] if `name` is `None` and the files declare more than one locket.
    pub fn locket(&self, name: Option<&Name>) -> Result<&Locket, Error> {
        match name {
            Some(name) => self
                .lockets
                .get(name)
                .ok_or_else(|| Error::NoLocket(name.clone())),
            None => {
                let mut lockets = self.lockets.values();
                match (lockets.next(), lockets.next()) {
                    (Some(locket), None) => Ok(locket),
                    _ => Err(Error::Several(self.lockets.keys().cloned().collect())),
                }
            }
        }
    }
}

/// Returns each account of `locket`'s `accounts`, whose provider runs in the operator's kernel
/// with the account's options as its settings.
#[must_use]
pub fn accounts(locket: &Locket) -> BTreeSet<Account> {
    let vendors = locket.accounts.iter();
    vendors
        .flat_map(|(vendor, accounts)| {
            accounts.iter().map(move |(name, options)| Account {
                vendor: vendor.clone(),
                name: name.clone(),
                at: At::Command {
                    settings: options.to_string(),
                },
            })
        })
        .collect()
}

/// Returns the account `name` of `vendor` in `accounts`.
pub(crate) fn filed<'a>(
    accounts: &'a BTreeSet<Account>,
    vendor: &Name,
    name: &str,
) -> Option<&'a Account> {
    (accounts.iter()).find(|account| account.vendor == *vendor && account.name == name)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use schema::Name;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn a_locket_is_named_where_the_files_declare_several() {
        let locket = |name: Name| {
            let locket = Locket {
                name: name.clone(),
                relay: None,
                bucket: None,
                hosts: BTreeMap::new(),
                apps: BTreeMap::new(),
                accounts: BTreeMap::new(),
            };
            (name, locket)
        };
        let (home, work) = (Name::from_static("home"), Name::from_static("work"));
        let lockets = BTreeMap::from([locket(home.clone()), locket(work.clone())]);
        let files = Files::new(lockets, []).expect("a chain");
        assert_eq!(files.locket(None), Err(Error::Several(vec![home, work])));
        let other = Name::from_static("other");
        assert_eq!(files.locket(Some(&other)), Err(Error::NoLocket(other)));
    }

    #[test]
    fn a_machines_account_is_configured_or_a_host() {
        let guest = |host: Name| {
            let mut lockets = Fixture::new().printed.lockets;
            let fixture = lockets.get_mut(&FIXTURE).expect("the fixture");
            let mac = fixture.hosts.get_mut(&MAC).expect("the Mac");
            mac.machine = Some(Vendored {
                vendor: HYPERVISOR,
                options: Machine {
                    account: Accounted::Host(host),
                    settings: serde_json::Map::new(),
                },
            });
            Files::new(lockets, [])
        };
        let files = guest(EXETER).expect("the files");
        let machine = files.lockets[&FIXTURE].hosts[&MAC].machine.clone();
        let account = machine.map(|machine| machine.options.account);
        assert_eq!(account, Some(Accounted::Host(EXETER)));
        let unaccounted = Error::Unaccounted {
            host: MAC,
            vendor: HYPERVISOR,
            account: "studio".to_owned(),
        };
        assert_eq!(guest(Name::from_static("studio")), Err(unaccounted));
    }
}
