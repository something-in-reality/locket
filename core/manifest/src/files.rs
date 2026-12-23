//! A locket's directory, and the accounts that it configures.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::Sealed;
use schema::Name;

use crate::{At, Error, Locket, SecretFile};

/// A locket's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    pub locket: Locket,
    pub sealed: BTreeMap<SecretFile, Sealed>,
}

/// A vendor's account, `accounts.<vendor>.<account>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Account {
    pub vendor: Name,
    pub name: String,
    /// The account's options, as JSON.
    pub settings: String,
}

impl fmt::Display for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.vendor, self.name)
    }
}

impl Files {
    /// The file of a directory's one locket.
    pub const LOCKET: &'static str = "locket.nix";

    /// The directory of the files of several lockets, each `<name>.nix`.
    pub const CHAIN: &'static str = "chain";

    /// Returns the files of a locket's directory.
    pub fn new(locket: Locket, sealed: BTreeMap<String, Sealed>) -> Result<Files, Error> {
        let sealed = sealed
            .into_iter()
            .map(|(path, sealed)| Ok((path.parse()?, sealed)))
            .collect::<Result<_, Error>>()?;
        Ok(Files { locket, sealed })
    }
}

/// Returns each account that the files configure, or that a host's machine names.
#[must_use]
pub fn accounts(locket: &Locket) -> BTreeSet<Account> {
    let account = |vendor: &Name, name: &str, settings| Account {
        vendor: vendor.clone(),
        name: name.to_owned(),
        settings,
    };
    let configured = locket.accounts.iter().flat_map(|(vendor, accounts)| {
        let accounts = accounts.iter();
        accounts.map(move |(name, options)| account(vendor, name, options.to_string()))
    });
    let mut accounts: BTreeSet<Account> = configured.collect();
    for machine in (locket.hosts.values()).filter_map(|host| host.machine.as_ref()) {
        if let At::Account(name) = &machine.at
            && filed(&accounts, &machine.vendor, name).is_none()
        {
            accounts.insert(account(&machine.vendor, name, "{}".to_owned()));
        }
    }
    accounts
}

pub(crate) fn filed<'a>(
    accounts: &'a BTreeSet<Account>,
    vendor: &Name,
    name: &str,
) -> Option<&'a Account> {
    (accounts.iter()).find(|account| account.vendor == *vendor && account.name == name)
}
