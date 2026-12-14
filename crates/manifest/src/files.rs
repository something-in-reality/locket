//! A locket's directory: its lockets as nix evaluates them, the accounts under `accounts/`, and
//! the names of the sealed files.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schema::Name;

use crate::{Error, Locket, SecretFile};

/// A locket's directory: each locket it declares, each vendor's account, and each sealed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    /// Each locket, keyed by name: the locket of `locket.nix`, or each locket of a chain.
    pub lockets: BTreeMap<Name, Locket>,
    /// Each vendor's account, with its file.
    pub accounts: BTreeSet<Account>,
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
    /// In the operator's kernel, with the text of the account's file.
    Command {
        /// The text of `accounts/<vendor>/<account>.toml`.
        file: String,
    },
    /// On a host of the locket.
    Host(Name),
}

impl Account {
    /// Returns the account as its provider receives it. An account of a host has an empty file.
    #[must_use]
    pub fn provided(&self) -> schema::provider::Account {
        let file = match &self.at {
            At::Command { file } => file.clone(),
            At::Host(_) => String::new(),
        };
        schema::provider::Account {
            name: self.name.clone(),
            file,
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
    /// The file of a locket that is not part of a chain.
    pub const LOCKET: &'static str = "locket.nix";

    /// The directory that contains a chain's lockets.
    pub const CHAIN: &'static str = "chain";

    /// The directory that contains the vendors' accounts.
    pub const ACCOUNTS: &'static str = "accounts";

    /// Returns the files of a locket's directory: `lockets`, as nix evaluates them; `accounts`,
    /// the text of each account's file by its path in the directory
    /// (`accounts/<vendor>/<account>.toml`); and `sealed`, the path of each sealed file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unknown`] for a path that is not a file of the locket,
    /// [`Error::Unaccounted`] for a machine whose account is neither a file under
    /// `accounts/<vendor>/` nor a host of its locket, and [`Error::Grammar`] for a sealed file at
    /// a path where no sealed file belongs.
    pub fn new<'a>(
        lockets: BTreeMap<Name, Locket>,
        accounts: impl IntoIterator<Item = (&'a str, &'a str)>,
        sealed: impl IntoIterator<Item = &'a str>,
    ) -> Result<Files, Error> {
        let mut accounted = BTreeSet::new();
        for (path, text) in accounts {
            let unknown = || Error::Unknown(path.to_owned());
            let [Files::ACCOUNTS, vendor, file] = path.split('/').collect::<Vec<_>>()[..] else {
                return Err(unknown());
            };
            let account = file.strip_suffix(".toml").ok_or_else(unknown)?;
            accounted.insert(Account {
                vendor: vendor.parse().map_err(|_| unknown())?,
                name: account.to_owned(),
                at: At::Command {
                    file: text.to_owned(),
                },
            });
        }
        for locket in lockets.values() {
            for (host, configured) in &locket.hosts {
                if let Some(machine) = &configured.machine {
                    locket.account(&accounted, host, machine)?;
                }
            }
        }
        let sealed = sealed
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()?;
        Ok(Files {
            lockets,
            accounts: accounted,
            sealed,
        })
    }

    /// Returns the account `name` of `vendor`, or `None` if the files have no such account.
    #[must_use]
    pub fn account(&self, vendor: &Name, name: &str) -> Option<&Account> {
        filed(&self.accounts, vendor, name)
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
            };
            (name, locket)
        };
        let (home, work) = (Name::from_static("home"), Name::from_static("work"));
        let lockets = BTreeMap::from([locket(home.clone()), locket(work.clone())]);
        let files = Files::new(lockets, [], []).expect("a chain");
        assert_eq!(files.locket(None), Err(Error::Several(vec![home, work])));
        let other = Name::from_static("other");
        assert_eq!(files.locket(Some(&other)), Err(Error::NoLocket(other)));
    }

    #[test]
    fn a_path_of_no_locket_file_is_refused() {
        for path in [
            "accounts/cloudflare/example.org.json",
            "accounts/cloudflare.toml",
        ] {
            let lockets = Fixture::new().printed.lockets;
            let refused = Files::new(lockets, [(path, "")], []);
            assert_eq!(refused, Err(Error::Unknown(path.to_owned())));
        }
    }

    #[test]
    fn a_machines_account_is_a_file_or_a_host() {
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
            Files::new(lockets, [], [])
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
