//! A locket's directory: the locket as nix evaluates it, and the names of the sealed files; and the
//! accounts the locket configures.

use std::collections::BTreeSet;
use std::fmt;

use schema::Name;

use crate::{At, Error, Locket, SecretFile};

/// A locket's directory: the locket it declares, and each sealed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    /// The locket.
    pub locket: Locket,
    /// Each sealed file.
    pub sealed: BTreeSet<SecretFile>,
}

/// A vendor's account, `accounts.<vendor>.<account>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Account {
    /// The vendor; its provider is the component with the same name.
    pub vendor: Name,
    /// The account's name.
    pub name: String,
    /// The account's options, as JSON.
    pub settings: String,
}

impl Account {
    /// Returns the account as its provider receives it.
    #[must_use]
    pub fn provided(&self) -> schema::provider::Account {
        schema::provider::Account {
            name: self.name.clone(),
            settings: self.settings.clone(),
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

    /// The directory that contains each vendor's sealed token.
    pub const ACCOUNTS: &'static str = "accounts";

    /// Returns the files of a locket's directory: `locket`, as nix evaluates it, and `sealed`, the
    /// path of each sealed file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Parse`] for a sealed file at a path where no sealed file belongs.
    pub fn new<'a>(
        locket: Locket,
        sealed: impl IntoIterator<Item = &'a str>,
    ) -> Result<Files, Error> {
        let sealed = sealed
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()?;
        Ok(Files { locket, sealed })
    }
}

/// Returns each account of `locket`: each of `accounts`, with its options as its settings, and each
/// that a host's machine names, which needs no other line.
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

/// Returns the account `name` of `vendor` in `accounts`.
pub(crate) fn filed<'a>(
    accounts: &'a BTreeSet<Account>,
    vendor: &Name,
    name: &str,
) -> Option<&'a Account> {
    (accounts.iter()).find(|account| account.vendor == *vendor && account.name == name)
}
