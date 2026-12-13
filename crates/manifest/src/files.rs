//! Types for the locket's files: `locket.toml` or each `chain/<name>.toml` as nix read it, the
//! accounts under `accounts/`, and the names of the sealed files.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use identity::RelayUrl;
use schema::declaration::Platform;
use schema::{Hostname, Name};
use serde::Deserialize;
use serde::de::{self, Deserializer};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as};

use crate::{Error, Read, SecretFile, UserName};

/// The locket's files: each locket the directory declares, each vendor's accounts, and each
/// sealed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    /// Each locket, keyed by name: the locket of `locket.toml`, or each locket of a chain.
    pub lockets: BTreeMap<Name, Locket>,
    /// Each vendor's account, with its file.
    pub accounts: BTreeSet<Account>,
    /// Each sealed file.
    pub sealed: BTreeSet<SecretFile>,
}

/// A locket: `locket.toml`, or a file of a chain.
///
/// ```toml
/// [locket]
/// name  = "home"               # the locket's name; a chain's file is named by its stem
/// relay = "relay.example.org"  # optional: the hostname at which the locket's relay is served
///
/// [hosts.exeter]
/// platform = "aarch64-linux"
/// machine  = { google-cloud = { account = "acme", zone = "australia-southeast1-b", machine-type = "c4a-standard-1" } }
/// roles    = ["log", "object", "edge"]
/// modules  = ["base", "mail-server/stalwart"]
/// users    = ["dyl"]
///
/// [apps.site]
/// source    = "github:example/site"
/// hosts     = ["exeter"]
/// hostnames = ["example.org"]
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locket {
    /// The locket's name, from which its key is derived.
    pub name: Name,
    /// The path of the locket's file in the locket's directory.
    pub file: String,
    /// The relay that every host's endpoint uses in addition to iroh's, at the hostname given in
    /// the file, or `None` to use only iroh's.
    pub relay: Option<RelayUrl>,
    /// Each host, keyed by name.
    pub hosts: BTreeMap<Name, Host>,
    /// Each app, keyed by name.
    pub apps: BTreeMap<Name, App>,
}

/// A host as declared in the locket's file.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The nix system string.
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    /// The vendor that creates the host's machine, with the account and the settings, or `None`
    /// for a machine that a person provides.
    #[serde(default)]
    pub machine: Option<Machine>,
    /// The host's roles.
    pub roles: BTreeSet<Role>,
    /// The parts the host is.
    pub modules: Vec<Part>,
    /// The host's users, each from `users/<user>/`.
    pub users: Vec<UserName>,
    /// Where a host with the role `object` stores objects: a vendor's bucket, as
    /// `objects = { <vendor> = { account, bucket } }`, or `None` for its disk.
    #[serde(default, deserialize_with = "objects")]
    pub objects: Option<Objects>,
}

/// A host's machine as `nix/machine.nix` evaluates it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Machine {
    /// The vendor whose provider creates the machine.
    pub vendor: Name,
    /// The account the machine is created in.
    #[serde(flatten)]
    pub account: Accounted,
    /// The vendor's settings.
    pub settings: serde_json::Map<String, serde_json::Value>,
}

/// The account a machine is created in, as the locket's file names it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Accounted {
    /// The vendor's account `accounts/<vendor>/<account>.toml`.
    Account(String),
    /// A host of the locket, which runs the vendor's provider.
    Host(Name),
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

/// The bucket in which a host with the role `object` stores its objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Objects {
    /// The vendor whose provider creates the bucket.
    pub vendor: Name,
    /// The vendor's account in which the bucket is created.
    pub account: String,
    /// The bucket's name on the host.
    pub bucket: String,
}

/// The function of a host in the locket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub enum Role {
    /// The host stores the log.
    Log,
    /// The host stores the objects that the log names.
    Object,
    /// The host realises the derivations of its platform.
    Builder,
    /// The host is reachable from the internet and serves the locket's hostnames.
    Edge,
}

impl FromStr for Role {
    type Err = Error;

    fn from_str(text: &str) -> Result<Role, Error> {
        match text {
            "log" => Ok(Role::Log),
            "object" => Ok(Role::Object),
            "builder" => Ok(Role::Builder),
            "edge" => Ok(Role::Edge),
            _ => Err(Error::Grammar(format!(
                "expected `log`, `object`, `builder` or `edge`, found `{text}`"
            ))),
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Role::Log => "log",
            Role::Object => "object",
            Role::Builder => "builder",
            Role::Edge => "edge",
        })
    }
}

/// An entry of a host's `modules`: `<module>/<part>` for one part of `modules/<module>/`, or
/// `<module>` for every part of it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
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
    type Err = Error;

    /// Parses `<module>` or `<module>/<part>`.
    fn from_str(text: &str) -> Result<Part, Error> {
        let refused = || {
            Error::Grammar(format!(
                "expected `<module>` or `<module>/<part>`, found `{text}`"
            ))
        };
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

/// An app as placed by the locket's file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// The app's flake reference. The app follows the reference's branch unless the reference
    /// pins a revision.
    pub source: String,
    /// The hosts the app runs on, with one instance on each.
    pub hosts: Vec<Name>,
    /// The hostnames the app serves.
    pub hostnames: Vec<Hostname>,
}

/// A locket's file as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    #[serde(default)]
    locket: Table,
    #[serde(default)]
    hosts: BTreeMap<Name, Host>,
    #[serde(default)]
    apps: BTreeMap<Name, App>,
}

/// The table `[locket]`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    #[serde(default)]
    name: Option<Name>,
    #[serde(default)]
    relay: Option<Hostname>,
}

impl Files {
    /// The file of a locket that is not part of a chain.
    pub const LOCKET: &'static str = "locket.toml";

    /// The directory that contains a chain's lockets.
    pub const CHAIN: &'static str = "chain";

    /// The directory that contains the vendors' accounts.
    pub const ACCOUNTS: &'static str = "accounts";

    /// Returns the locket's files, parsed from `lockets`, each locket's file as nix read it,
    /// keyed by the name nix gave it; `accounts`, the text of each account's file, keyed by its
    /// path in the locket's directory (`accounts/<vendor>/<account>.toml`); and `sealed`, the path
    /// of each sealed file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Lockets`] if there is no locket, or if `locket.toml` exists alongside a
    /// chain; [`Error::Value`] for a file its grammar rejects; [`Error::Named`] for a chain's file
    /// that sets a name, or a `locket.toml` whose name differs from the one nix gave it;
    /// [`Error::Unknown`] for a path that is not a file of the locket; [`Error::Unaccounted`] for
    /// a machine whose account is neither a file under `accounts/<vendor>/` nor a host of its
    /// locket; and [`Error::Grammar`] for a sealed file at a path where no sealed file belongs.
    pub fn parse<'a>(
        lockets: &BTreeMap<String, Read>,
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
        let single = lockets.values().any(|read| read.file == Files::LOCKET);
        if lockets.is_empty() || (single && lockets.len() > 1) {
            return Err(Error::Lockets);
        }
        let mut parsed = BTreeMap::new();
        for (name, read) in lockets {
            let locket = Locket::parse(name, read)?;
            for (host, stated) in &locket.hosts {
                if let Some(machine) = &stated.machine {
                    locket.account(&accounted, host, machine)?;
                }
            }
            parsed.insert(locket.name.clone(), locket);
        }
        let sealed = sealed
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()?;
        Ok(Files {
            lockets: parsed,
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

impl Locket {
    /// Returns the locket that nix read as `read` and named `name`. A `locket.toml` is named by
    /// its `[locket] name`, and a chain's file by its stem.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Files::parse`].
    pub fn parse(name: &str, read: &Read) -> Result<Locket, Error> {
        let file = read.file.as_str();
        let stated: Stated = crate::json(&read.stated, file)?;
        let named = || Error::Named(file.to_owned());
        let name: Name = name.parse().map_err(|_| named())?;
        let chained = file != Files::LOCKET;
        match (&stated.locket.name, chained) {
            (Some(stated), false) if *stated == name => {}
            (None, true) => {}
            _ => return Err(named()),
        }
        let relay = (stated.locket.relay)
            .map(|hostname| relay(&hostname, file, "locket.relay"))
            .transpose()?;
        Ok(Locket {
            name,
            file: file.to_owned(),
            relay,
            hosts: stated.hosts,
            apps: stated.apps,
        })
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
        machine: &Machine,
    ) -> Result<Account, Error> {
        let vendor = &machine.vendor;
        let account = match &machine.account {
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
            account: match &machine.account {
                Accounted::Account(name) => name.clone(),
                Accounted::Host(name) => name.to_string(),
            },
        })
    }

    /// Returns the names of the hosts with the role `role`.
    pub fn with(&self, role: Role) -> impl Iterator<Item = &Name> {
        let hosts = self.hosts.iter();
        hosts
            .filter(move |(_, host)| host.roles.contains(&role))
            .map(|(name, _)| name)
    }
}

/// Returns the relay served at the hostname `name`, given by the key `key` of the file `file`.
///
/// # Errors
///
/// Returns [`Error::Value`] if `name` is not a hostname.
pub(crate) fn relay(name: &str, file: &str, key: &str) -> Result<RelayUrl, Error> {
    format!("https://{name}/")
        .parse()
        .map_err(|_| Error::Value {
            file: file.to_owned(),
            key: key.to_owned(),
            message: format!("expected a hostname, found `{name}`"),
        })
}

/// Returns the account `name` of `vendor` in `accounts`.
pub(crate) fn filed<'a>(
    accounts: &'a BTreeSet<Account>,
    vendor: &Name,
    name: &str,
) -> Option<&'a Account> {
    (accounts.iter()).find(|account| account.vendor == *vendor && account.name == name)
}

/// Reads a host's `objects`: one vendor, with its account and bucket.
fn objects<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Objects>, D::Error> {
    /// A vendor's table of `objects`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Stated {
        account: String,
        bucket: String,
    }

    let stated = BTreeMap::<Name, Stated>::deserialize(deserializer)?;
    let mut vendors = stated.into_iter();
    let (Some((vendor, stated)), None) = (vendors.next(), vendors.next()) else {
        return Err(de::Error::custom(
            "expected one vendor, with its `account` and `bucket`",
        ));
    };
    Ok(Some(Objects {
        vendor,
        account: stated.account,
        bucket: stated.bucket,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use schema::Name;
    use serde_json::json;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn locket_toml_or_a_chain_but_not_both() {
        let read = |name: &str, file: &str, stated| {
            let read = Read {
                file: file.to_owned(),
                stated,
            };
            (name.to_owned(), read)
        };
        let lockets = BTreeMap::from([
            read(
                "home",
                "locket.toml",
                json!({ "locket": { "name": "home" } }),
            ),
            read("work", "chain/work.toml", json!({})),
        ]);
        assert_eq!(Files::parse(&lockets, [], []), Err(Error::Lockets));
        assert_eq!(Files::parse(&BTreeMap::new(), [], []), Err(Error::Lockets));
    }

    #[test]
    fn a_chain_file_is_named_by_its_stem_alone() {
        let read = Read {
            file: "chain/work.toml".to_owned(),
            stated: json!({ "locket": { "name": "work" } }),
        };
        let lockets = BTreeMap::from([("work".to_owned(), read)]);
        let named = Error::Named("chain/work.toml".to_owned());
        assert_eq!(Files::parse(&lockets, [], []), Err(named));
    }

    #[test]
    fn a_locket_is_named_where_the_files_state_several() {
        let read = |name: &str| {
            let file = format!("chain/{name}.toml");
            let read = Read {
                file,
                stated: json!({}),
            };
            (name.to_owned(), read)
        };
        let lockets = BTreeMap::from([read("home"), read("work")]);
        let files = Files::parse(&lockets, [], []).expect("a chain");
        let several = vec![Name::from_static("home"), Name::from_static("work")];
        assert_eq!(files.locket(None), Err(Error::Several(several)));
        let other = Name::from_static("other");
        assert_eq!(files.locket(Some(&other)), Err(Error::NoLocket(other)));
    }

    #[test]
    fn a_path_of_no_locket_file_is_refused() {
        let printed = Fixture::new().printed;
        for path in [
            "accounts/cloudflare/example.org.json",
            "accounts/cloudflare.toml",
        ] {
            let refused = Files::parse(&printed.lockets, [(path, "")], []);
            assert_eq!(refused, Err(Error::Unknown(path.to_owned())));
        }
    }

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
    fn a_machines_account_is_a_file_or_a_host() {
        let guest = |host: &str| {
            let mut printed = Fixture::new().printed;
            let fixture = printed.lockets.get_mut("fixture").expect("the fixture");
            fixture.stated["hosts"]["mac"]["machine"] = json!({
                "vendor": "hypervisor",
                "host": host,
                "settings": { "memory": "4GiB", "disk": "20GiB" },
            });
            Files::parse(&printed.lockets, [], [])
        };
        let files = guest("exeter").expect("the files");
        let machine = files.lockets[&FIXTURE].hosts[&MAC].machine.clone();
        let account = machine.map(|machine| machine.account);
        assert_eq!(account, Some(Accounted::Host(EXETER)));
        let unaccounted = Error::Unaccounted {
            host: MAC,
            vendor: HYPERVISOR,
            account: "studio".to_owned(),
        };
        assert_eq!(guest("studio"), Err(unaccounted));
    }
}
