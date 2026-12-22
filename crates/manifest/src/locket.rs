//! A locket as its files configure it: `locket.nix`, each host's `hosts/<host>.nix` and each vendor's
//! `accounts/<vendor>.nix`, which nix evaluates as one.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use identity::{Credential, Names, RelayUrl, Root, Seed};
use schema::declaration::Platform;
use schema::{Hostname, Name, ParseError};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, DisplayFromStr, SerializeDisplay, serde_as};

use crate::{Error, UserName};

/// The options of a vendor, which only its provider reads, by name.
type Options = serde_json::Map<String, serde_json::Value>;

/// A locket's files as nix evaluates them with locket's options, which have checked their shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locket {
    /// The locket's name, from which its key is derived.
    pub name: Name,
    /// The hostname at which the locket's relay is served, or `None` to use only iroh's.
    pub relay: Option<Hostname>,
    /// The host that makes what is declared: builds, machines and accounts.
    pub builder: Option<Name>,
    /// The host that keeps the locket's events.
    pub database: Option<Name>,
    /// The host that faces the internet.
    pub edge: Option<Name>,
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
    /// What makes the host's machine, or `None` for a machine a person installs.
    pub machine: Option<Machine>,
    /// The parts the host's system is composed of.
    pub modules: Vec<Part>,
    /// The host's users, each `users/<user>/`.
    pub users: Vec<UserName>,
}

/// What makes a host's machine, written `{ <vendor> = { … }; }`: a vendor, and the vendor's
/// options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<Name, Options>", into = "BTreeMap<Name, Options>")]
pub struct Machine {
    /// The vendor, whose provider is the component of its name.
    pub vendor: Name,
    /// Where the vendor makes the machine.
    pub at: At,
    /// The vendor's other options.
    pub settings: Options,
}

/// Where a vendor makes a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum At {
    /// In an account of the vendor, the option `account`.
    Account(String),
    /// On a host of the locket, the option `host`.
    Host(Name),
}

impl TryFrom<BTreeMap<Name, Options>> for Machine {
    type Error = ParseError;

    /// Returns the machine that the one vendor of `vendors` makes.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] unless `vendors` has exactly one vendor, whose options have either an
    /// `account` or a `host`.
    fn try_from(vendors: BTreeMap<Name, Options>) -> Result<Machine, ParseError> {
        let refused = || {
            let options = serde_json::to_string(&vendors).unwrap_or_default();
            ParseError::new("machine: one vendor, with its `account` or `host`", options)
        };
        let mut entries = vendors.iter();
        let (Some((vendor, options)), None) = (entries.next(), entries.next()) else {
            return Err(refused());
        };
        let mut settings = options.clone();
        let named = ["account", "host"].map(|option| match settings.remove(option) {
            Some(serde_json::Value::String(name)) => Some(name),
            _ => None,
        });
        let at = match named {
            [Some(account), None] => At::Account(account),
            [None, Some(host)] => At::Host(host.parse().map_err(|_| refused())?),
            _ => return Err(refused()),
        };
        Ok(Machine {
            vendor: vendor.clone(),
            at,
            settings,
        })
    }
}

impl From<Machine> for BTreeMap<Name, Options> {
    fn from(machine: Machine) -> BTreeMap<Name, Options> {
        let mut options = machine.settings;
        let (option, name) = match machine.at {
            At::Account(account) => ("account", account),
            At::Host(host) => ("host", host.to_string()),
        };
        options.insert(option.to_owned(), name.into());
        BTreeMap::from([(machine.vendor, options)])
    }
}

/// A size as nix or `component.toml` writes it, `12GiB` or `64 MiB`, which is written back as its
/// number of bytes, the form that reads back exactly.
pub(crate) mod size {
    use bytesize::ByteSize;
    use schema::ParseError;
    use serde::de::Error as _;
    use serde::{Deserialize as _, Deserializer, Serializer};

    /// Reads a size, such as `12GiB`, `64 MiB` or `12884901888`.
    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ByteSize, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse()
            .map_err(|_| D::Error::custom(ParseError::new("size, as `64 MiB`", text)))
    }

    /// Writes `size` as its number of bytes.
    pub(super) fn serialize<S: Serializer>(
        size: &ByteSize,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&size.as_u64())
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

impl FromStr for Part {
    type Err = ParseError;

    /// Parses `<module>` or `<module>/<part>`.
    fn from_str(text: &str) -> Result<Part, ParseError> {
        let refused = || ParseError::new("part: `<module>` or `<module>/<part>`", text);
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

/// An app, `apps.<app>`: the flake input of its name, on a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// The host the app runs on.
    pub host: Name,
    /// The hostnames the app serves.
    pub hostnames: Vec<Hostname>,
}

impl Locket {
    /// Returns the URL of the locket's relay, served at its [`relay`](Locket::relay).
    #[must_use]
    pub fn relay_url(&self) -> Option<RelayUrl> {
        self.relay.as_ref().map(relay)
    }

    /// Returns the credential of the host `host`, derived from the root key `root`, with the
    /// locket's relay: the credential written into the disk of a machine as it is made, and that
    /// `locket key credential` writes for a machine a person installs.
    #[must_use]
    pub fn credential(&self, root: &Seed<Root>, host: &Name) -> Credential<identity::Host> {
        let names = Names {
            locket: self.name.clone(),
            host: host.clone(),
        };
        Credential::new(root, names, self.relay_url())
    }

    /// Returns the Mac whose hypervisor runs the host `host`, or `None` for a host that is not a
    /// guest.
    #[must_use]
    pub fn mac(&self, host: &Name) -> Option<&Name> {
        match &self.hosts.get(host)?.machine.as_ref()?.at {
            At::Host(mac) => Some(mac),
            At::Account(_) => None,
        }
    }

    /// Returns each guest of the Mac `mac`, by name.
    pub fn guests<'a>(&'a self, mac: &'a Name) -> impl Iterator<Item = &'a Name> + 'a {
        let hosts = self.hosts.keys();
        hosts.filter(move |host| self.mac(host) == Some(mac))
    }
}

/// The component that makes what is declared, by the name the locket's file gives its host.
pub(crate) const BUILDER: Name = Name::from_static("builder");

/// The component that faces the internet, by the name the locket's file gives its host.
pub(crate) const EDGE: Name = Name::from_static("edge");

/// Returns the URL of the relay served at `hostname`.
pub(crate) fn relay(hostname: &Hostname) -> RelayUrl {
    format!("https://{hostname}/")
        .parse()
        .expect("a hostname is a URL's host")
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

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
    fn a_machine_is_made_by_one_vendor_in_an_account_or_on_a_host() {
        let account = json!({ "google-cloud": { "account": "acme", "disk": "50GiB" } });
        let host = json!({ "hypervisor": { "host": "laptop", "memory": "12GiB" } });
        let at = [
            At::Account("acme".to_owned()),
            At::Host(Name::from_static("laptop")),
        ];
        for ((printed, at), setting) in [account, host].into_iter().zip(at).zip(["disk", "memory"])
        {
            let machine: Machine = serde_json::from_value(printed.clone()).expect("read");
            assert_eq!(machine.at, at);
            assert_eq!(machine.settings.keys().collect::<Vec<_>>(), [setting]);
            assert_eq!(serde_json::to_value(&machine).expect("written"), printed);
        }
        for refused in [
            json!({}),
            json!({ "hypervisor": { "memory": "12GiB" } }),
            json!({ "hypervisor": { "host": "laptop", "account": "acme" } }),
            json!({ "hypervisor": { "host": "laptop" }, "google-cloud": { "account": "acme" } }),
        ] {
            assert_matches!(serde_json::from_value::<Machine>(refused), Err(_));
        }
    }
}
