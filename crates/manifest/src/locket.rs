//! A locket's file, `locket.nix` or a chain's `chain/<name>.nix`, as nix evaluates it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use identity::RelayUrl;
use schema::declaration::Platform;
use schema::{Hostname, Name};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, DisplayFromStr, SerializeDisplay, serde_as};

use crate::files::filed;
use crate::{Account, At, Error, UserName};

/// A locket's file as nix evaluates it with locket's options, which have checked its shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locket {
    /// The locket's name, from which its key is derived.
    pub name: Name,
    /// The hostname at which the locket's relay is served, or `None` to use only iroh's.
    pub relay: Option<Hostname>,
    /// The bucket in which the database keeps bodies, or `None` for the disk of each host with
    /// the role `database` or `replica`.
    pub bucket: Option<Vendored<BucketOptions>>,
    /// Each host, by name.
    pub hosts: BTreeMap<Name, Host>,
    /// Each app, by name.
    pub apps: BTreeMap<Name, App>,
    /// Each vendor's accounts, keyed by vendor and then by name, with the vendor's options.
    pub accounts: BTreeMap<Name, BTreeMap<String, serde_json::Value>>,
}

/// A host, `hosts.<host>`.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The nix system the host runs.
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    /// The vendor that creates the host's machine, or `None` for a machine a person installs.
    pub machine: Option<Vendored<Machine>>,
    /// The host's roles.
    pub roles: BTreeSet<Role>,
    /// The platforms the host builds where it has the role `builder`: its own, unless the file
    /// configures others.
    #[serde_as(as = "BTreeSet<DisplayFromStr>")]
    pub builds: BTreeSet<Platform>,
    /// The parts the host's system is composed of.
    pub modules: Vec<Part>,
    /// The host's users, each `users/<user>/`.
    pub users: Vec<UserName>,
}

/// One vendor's options, written `{ <vendor> = { … }; }`: a host's machine, or the locket's
/// bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    try_from = "BTreeMap<Name, T>",
    into = "BTreeMap<Name, T>",
    bound(serialize = "T: Clone + Serialize")
)]
pub struct Vendored<T> {
    /// The vendor, whose provider is the component of its name.
    pub vendor: Name,
    /// The vendor's options.
    pub options: T,
}

impl<T> TryFrom<BTreeMap<Name, T>> for Vendored<T> {
    type Error = Error;

    /// Returns the one vendor's options of `vendors`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Grammar`] unless `vendors` has exactly one vendor.
    fn try_from(vendors: BTreeMap<Name, T>) -> Result<Vendored<T>, Error> {
        let mut vendors = vendors.into_iter();
        match (vendors.next(), vendors.next()) {
            (Some((vendor, options)), None) => Ok(Vendored { vendor, options }),
            _ => Err(Error::Grammar("expected one vendor".to_owned())),
        }
    }
}

impl<T> From<Vendored<T>> for BTreeMap<Name, T> {
    fn from(vendored: Vendored<T>) -> BTreeMap<Name, T> {
        BTreeMap::from([(vendored.vendor, vendored.options)])
    }
}

/// A machine's options: the account it is created in, and the vendor's other options, its
/// settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// The account the machine is created in.
    #[serde(flatten)]
    pub account: Accounted,
    /// The vendor's other options.
    #[serde(flatten)]
    pub settings: serde_json::Map<String, serde_json::Value>,
}

/// The account a machine is created in, as its options name it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Accounted {
    /// An account of `accounts.<vendor>`.
    Account(String),
    /// A host of the locket, which runs the vendor's provider.
    Host(Name),
}

/// A bucket's options: the account it is created in, and its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BucketOptions {
    /// The vendor's account in which the bucket is created.
    pub account: String,
    /// The bucket's name in the locket.
    pub bucket: String,
}

/// The function of a host in the locket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The host is a voter of the database.
    Database,
    /// The host keeps a full copy of the database, which never blocks a write.
    Replica,
    /// The host realises the derivations of its platform.
    Builder,
    /// The host is reachable from the internet and serves the locket's hostnames.
    Edge,
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Role::Database => "database",
            Role::Replica => "replica",
            Role::Builder => "builder",
            Role::Edge => "edge",
        })
    }
}

/// An entry of a host's `modules`: `<module>/<part>` for one part of `modules/<module>/`, or
/// `<module>` for every part of it.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Part {
    /// The module.
    pub module: Name,
    /// The part, or `None` for every part of the module.
    pub part: Option<Name>,
}

impl Part {
    /// Returns whether the entry includes the part `part` of the module `module`.
    #[must_use]
    pub fn takes(&self, module: &Name, part: &Name) -> bool {
        &self.module == module && self.part.as_ref().is_none_or(|taken| taken == part)
    }
}

/// The error of parsing a [`Part`]: the text is not `<module>` or `<module>/<part>`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("expected `<module>` or `<module>/<part>`, found `{0}`")]
pub struct InvalidPart(String);

impl FromStr for Part {
    type Err = InvalidPart;

    /// Parses `<module>` or `<module>/<part>`.
    fn from_str(text: &str) -> Result<Part, InvalidPart> {
        let refused = || InvalidPart(text.to_owned());
        let (module, part) = match text.split_once('/') {
            Some((module, part)) => (module, Some(part.parse().map_err(|_| refused())?)),
            None => (text, None),
        };
        Ok(Part {
            module: module.parse().map_err(|_| refused())?,
            part,
        })
    }
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.part {
            Some(part) => write!(f, "{}/{part}", self.module),
            None => write!(f, "{}", self.module),
        }
    }
}

/// An app, `apps.<app>`: the flake input of its name, placed on hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// The hosts the app runs on, with one instance on each.
    pub hosts: Vec<Name>,
    /// The hostnames the app serves.
    pub hostnames: Vec<Hostname>,
}

impl Locket {
    /// Returns the URL of the locket's relay, served at its [`relay`](Locket::relay).
    #[must_use]
    pub fn relay_url(&self) -> Option<RelayUrl> {
        self.relay.as_ref().map(relay)
    }

    /// Returns the names of the hosts with the role `role`.
    pub fn with(&self, role: Role) -> impl Iterator<Item = &Name> {
        let hosts = self.hosts.iter();
        hosts
            .filter(move |(_, host)| host.roles.contains(&role))
            .map(|(name, _)| name)
    }

    /// Returns the account in `accounts` that the machine `machine` of the host `host` is created
    /// in.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unaccounted`] if the machine names neither an account in `accounts` nor a
    /// host of the locket.
    pub(crate) fn account(
        &self,
        accounts: &BTreeSet<Account>,
        host: &Name,
        machine: &Vendored<Machine>,
    ) -> Result<Account, Error> {
        let vendor = &machine.vendor;
        let account = match &machine.options.account {
            Accounted::Account(name) => filed(accounts, vendor, name).cloned(),
            Accounted::Host(name) => self.hosts.contains_key(name).then(|| Account {
                vendor: vendor.clone(),
                name: name.to_string(),
                at: At::Host(name.clone()),
            }),
        };
        account.ok_or_else(|| Error::Unaccounted {
            host: host.clone(),
            vendor: vendor.clone(),
            account: match &machine.options.account {
                Accounted::Account(name) => name.clone(),
                Accounted::Host(name) => name.to_string(),
            },
        })
    }
}

/// Returns the URL of the relay served at `hostname`.
pub(crate) fn relay(hostname: &Hostname) -> RelayUrl {
    format!("https://{hostname}/")
        .parse()
        .expect("a hostname is a URL's host")
}

#[cfg(test)]
mod tests {
    use schema::Name;
    use serde_json::json;

    use crate::*;

    #[test]
    fn a_module_entry_takes_one_part_or_every_part() {
        let (mail, web) = (Name::from_static("mail"), Name::from_static("web"));
        let (server, dmarc) = (Name::from_static("server"), Name::from_static("dmarc"));
        let every: Part = "mail".parse().expect("a module");
        let one: Part = "mail/server".parse().expect("a part");
        let taken = [
            every.takes(&mail, &server),
            every.takes(&mail, &dmarc),
            one.takes(&mail, &server),
            one.takes(&mail, &dmarc),
            one.takes(&web, &server),
        ];
        assert_eq!(taken, [true, true, true, false, false]);
    }

    #[test]
    fn a_machine_is_its_vendors_account_or_host_and_other_options() {
        let printed = json!({
            "google-cloud": { "account": "acme", "zone": "australia-southeast1-b" },
        });
        let machine: Vendored<Machine> = serde_json::from_value(printed.clone()).expect("read");
        assert_eq!(machine.vendor, "google-cloud");
        assert_eq!(
            machine.options.account,
            Accounted::Account("acme".to_owned())
        );
        assert_eq!(
            machine.options.settings.keys().collect::<Vec<_>>(),
            ["zone"]
        );
        assert_eq!(serde_json::to_value(&machine).expect("written"), printed);
    }
}
