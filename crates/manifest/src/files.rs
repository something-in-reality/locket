//! The locket's files as types: `locket.toml` or each `chain/<name>.toml` as nix read it, the
//! accounts under `accounts/`, and the names of the sealed files.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use bytesize::ByteSize;
use identity::RelayUrl;
use schema::declaration::{Machine, Platform};
use schema::provider::machine::Guest;
use schema::{Hostname, Name};
use serde::Deserialize;
use serde::de::{self, Deserializer};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as};

use crate::{Error, Read, SecretFile, UserName};

/// The locket's files: each locket the directory states, each vendor's accounts, and each sealed
/// file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    /// Each locket, by name: the one of `locket.toml`, or each of a chain.
    pub lockets: BTreeMap<Name, Locket>,
    /// Each vendor's accounts, by the vendor, each account's file by the account's name.
    pub accounts: BTreeMap<Name, BTreeMap<String, String>>,
    /// Each sealed file.
    pub sealed: BTreeSet<SecretFile>,
}

/// A locket: `locket.toml`, or a file of a chain.
///
/// ```toml
/// [locket]
/// name  = "home"               # the locket's; a chain's file is named by its stem instead
/// relay = "relay.example.org"  # optional: the hostname the locket's relay is served at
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
    /// The locket's name, by which its key derives.
    pub name: Name,
    /// Its file's path in the locket's directory.
    pub file: String,
    /// The relay every host's endpoint uses beside iroh's, at the hostname the file states;
    /// `None` for iroh's alone.
    pub relay: Option<RelayUrl>,
    /// Each host, by name.
    pub hosts: BTreeMap<Name, Host>,
    /// Each app, by name.
    pub apps: BTreeMap<Name, App>,
}

/// A host as the locket's file states it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// Nix's system.
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    /// The provider that makes its machine, the account it makes it in, and its settings for it:
    /// `{ <vendor> = { account, <settings>... } }`, or for a guest of a host of the locket
    /// `{ <vendor> = { host, memory, disk } }`; `None` for a machine a person brings.
    #[serde(default, deserialize_with = "machine")]
    pub machine: Option<Machine>,
    /// Its roles.
    pub roles: BTreeSet<Role>,
    /// The parts it is.
    pub modules: Vec<Part>,
    /// Its users, each `users/<user>/`.
    pub users: Vec<UserName>,
    /// Where it keeps objects, as a host of the role `object`: a vendor's bucket,
    /// `objects = { <vendor> = { account, bucket } }`; `None` for its disk.
    #[serde(default, deserialize_with = "objects")]
    pub objects: Option<Objects>,
}

/// The bucket a host of the role `object` keeps its objects in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Objects {
    /// The vendor whose provider makes it.
    pub vendor: Name,
    /// The account of the vendor it is made in.
    pub account: String,
    /// Its name on the host.
    pub bucket: String,
}

/// What a host is to the locket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub enum Role {
    /// It keeps the log.
    Log,
    /// It keeps the objects the log names.
    Object,
    /// It realises the derivations of its platform.
    Builder,
    /// It is reachable from the internet: it serves the locket's hostnames.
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

/// An entry of a host's `modules`: `<module>/<part>`, the part of `modules/<module>/`, or
/// `<module>`, each part of it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub struct Part {
    /// The module.
    pub module: Name,
    /// The part; `None` for each part of the module.
    pub part: Option<Name>,
}

impl Part {
    /// Returns whether the entry takes the part `part` of the module `module`.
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

/// An app as the locket's file places it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// Its flake reference: it follows the reference's branch unless the reference pins a revision.
    pub source: String,
    /// The hosts it runs on, one instance each.
    pub hosts: Vec<Name>,
    /// The hostnames it serves.
    pub hostnames: Vec<Hostname>,
}

/// A locket's file as it states it.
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
    /// The file of a locket that is no chain's.
    pub const LOCKET: &'static str = "locket.toml";

    /// The directory of a chain's lockets.
    pub const CHAIN: &'static str = "chain";

    /// The directory of the vendors' accounts.
    pub const ACCOUNTS: &'static str = "accounts";

    /// Returns the locket's files: `lockets`, each locket's file as nix read it, by the name nix
    /// gave it; `accounts`, each account's file by its path in the locket's directory
    /// (`accounts/<vendor>/<account>.toml`), as its text; and `sealed`, the path of each sealed
    /// file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Lockets`] for no locket, or `locket.toml` beside a chain; [`Error::Value`]
    /// for a file its grammar refuses; [`Error::Named`] for a chain's file that states a name, or
    /// `locket.toml` whose name is not the one nix gave it; [`Error::Unknown`] for a path of no
    /// file of the locket; [`Error::Unaccounted`] for a machine whose account is no file under
    /// `accounts/<vendor>/` and no host of its locket; and [`Error::Grammar`] for a sealed file at
    /// no place of one.
    pub fn parse<'a>(
        lockets: &BTreeMap<String, Read>,
        accounts: impl IntoIterator<Item = (&'a str, &'a str)>,
        sealed: impl IntoIterator<Item = &'a str>,
    ) -> Result<Files, Error> {
        let mut accounted: BTreeMap<Name, BTreeMap<String, String>> = BTreeMap::new();
        for (path, text) in accounts {
            let unknown = || Error::Unknown(path.to_owned());
            let [Files::ACCOUNTS, vendor, file] = path.split('/').collect::<Vec<_>>()[..] else {
                return Err(unknown());
            };
            let account = file.strip_suffix(".toml").ok_or_else(unknown)?;
            let vendor: Name = vendor.parse().map_err(|_| unknown())?;
            let held = accounted.entry(vendor).or_default();
            held.insert(account.to_owned(), text.to_owned());
        }
        let single = lockets.values().any(|read| read.file == Files::LOCKET);
        if lockets.is_empty() || (single && lockets.len() > 1) {
            return Err(Error::Lockets);
        }
        let mut parsed = BTreeMap::new();
        for (name, read) in lockets {
            let locket = Locket::parse(name, read)?;
            locket.accounted(&accounted)?;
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

    /// Returns the locket `name`, or, where `name` is `None`, the one locket the files state.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoLocket`] where the files state no locket `name`, and
    /// [`Error::Several`] where `name` is `None` and the files state several.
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
    /// Returns the locket nix read as `read` and named `name`: `locket.toml`, named by its
    /// `[locket] name`, or a chain's file, by its stem.
    ///
    /// # Errors
    ///
    /// As [`Files::parse`].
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

    /// Checks that each machine's account is a file of its vendor's under `accounts`, or a host
    /// of the locket.
    fn accounted(&self, accounts: &BTreeMap<Name, BTreeMap<String, String>>) -> Result<(), Error> {
        for (host, stated) in &self.hosts {
            let Some(machine) = &stated.machine else {
                continue;
            };
            let filed = (accounts.get(&machine.provider))
                .is_some_and(|files| files.contains_key(&machine.account));
            let hosted = (machine.account.parse::<Name>().ok())
                .is_some_and(|account| self.hosts.contains_key(&account));
            if !filed && !hosted {
                return Err(Error::Unaccounted {
                    host: host.clone(),
                    vendor: machine.provider.clone(),
                    account: machine.account.clone(),
                });
            }
        }
        Ok(())
    }

    /// Returns the hosts of the role `role`, by name.
    pub fn with(&self, role: Role) -> impl Iterator<Item = &Name> {
        let hosts = self.hosts.iter();
        hosts
            .filter(move |(_, host)| host.roles.contains(&role))
            .map(|(name, _)| name)
    }
}

/// Returns the relay served at the hostname `name`, which the key `key` of the file `file` states.
///
/// # Errors
///
/// Returns [`Error::Value`] where `name` is no hostname.
pub(crate) fn relay(name: &str, file: &str, key: &str) -> Result<RelayUrl, Error> {
    format!("https://{name}/")
        .parse()
        .map_err(|_| Error::Value {
            file: file.to_owned(),
            key: key.to_owned(),
            message: format!("expected a hostname, found `{name}`"),
        })
}

/// Reads a host's `machine`: one provider, and its [`Made`]: the account and the settings, kept
/// as the text of a TOML inline table.
fn machine<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Machine>, D::Error> {
    let stated = BTreeMap::<Name, Made>::deserialize(deserializer)?;
    let mut providers = stated.into_iter();
    let (Some((provider, made)), None) = (providers.next(), providers.next()) else {
        return Err(de::Error::custom("expected one vendor and its settings"));
    };
    Ok(Some(Machine {
        provider,
        account: made.account,
        settings: made.settings,
    }))
}

/// The key of a machine's table that names its account.
const ACCOUNT: &str = "account";

/// The key of a machine's table that names the host a guest runs on.
const HOST: &str = "host";

/// A vendor's table of a host's `machine`: where it states `host`, a guest of that host, of
/// locket's grammar ([`Guested`]); else the account the vendor makes the machine in, its
/// `account`, and the rest of the table, the vendor's settings.
struct Made {
    /// The account: the vendor's, or the host a guest runs on.
    account: String,
    /// The settings, as a TOML inline table: the vendor's, or the guest's [`Guest`].
    settings: String,
}

/// A guest as `locket.toml` states it: the host it runs on, its memory and its disk's size. Any
/// other key is refused by name.
#[serde_as]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Guested {
    host: String,
    #[serde_as(as = "DisplayFromStr")]
    memory: ByteSize,
    #[serde_as(as = "DisplayFromStr")]
    disk: ByteSize,
}

impl<'de> Deserialize<'de> for Made {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Made, D::Error> {
        let mut settings = toml::Table::deserialize(deserializer)?;
        if settings.contains_key(HOST) {
            let guest = Guested::deserialize(toml::Value::Table(settings))
                .map_err(|error| de::Error::custom(error.message()))?;
            let stated = Guest {
                memory: guest.memory.as_u64(),
                disk: guest.disk.as_u64(),
            };
            let settings =
                toml::Value::try_from(stated).expect("a guest is a table of TOML's values");
            return Ok(Made {
                account: guest.host,
                settings: settings.to_string(),
            });
        }
        match settings.remove(ACCOUNT) {
            Some(toml::Value::String(account)) => Ok(Made {
                account,
                settings: toml::Value::Table(settings).to_string(),
            }),
            _ => Err(de::Error::custom(format!(
                "expected `{ACCOUNT}`, the account the vendor makes the machine in, or `{HOST}`, the host a guest runs on"
            ))),
        }
    }
}

/// Reads a host's `objects`: one vendor, and its account and bucket.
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
    use std::assert_matches;
    use std::collections::BTreeMap;

    use schema::Name;
    use schema::declaration::Machine;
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
        let mut printed = Fixture::new().printed;
        let fixture = printed.lockets.get_mut("fixture").expect("the fixture");
        let mac = &mut fixture.stated["hosts"]["mac"];
        mac["machine"] =
            json!({ "hypervisor": { "host": "exeter", "memory": "4GiB", "disk": "20GiB" } });
        assert_matches!(Files::parse(&printed.lockets, [], []), Ok(_));
        let fixture = printed.lockets.get_mut("fixture").expect("the fixture");
        let mac = &mut fixture.stated["hosts"]["mac"];
        mac["machine"] =
            json!({ "hypervisor": { "host": "studio", "memory": "4GiB", "disk": "20GiB" } });
        let unaccounted = Error::Unaccounted {
            host: MAC,
            vendor: HYPERVISOR,
            account: "studio".to_owned(),
        };
        assert_eq!(Files::parse(&printed.lockets, [], []), Err(unaccounted));
    }
    /// Returns the files of the fixture with the machine of `mac` stated as `machine`.
    fn guested(machine: serde_json::Value) -> Result<Files, Error> {
        let mut printed = Fixture::new().printed;
        let fixture = printed.lockets.get_mut("fixture").expect("the fixture");
        fixture.stated["hosts"]["mac"]["machine"] = machine;
        Files::parse(&printed.lockets, [], [])
    }

    #[test]
    fn a_guest_is_stated_by_its_host_memory_and_disk() {
        let files = guested(
            json!({ "hypervisor": { "host": "exeter", "memory": "12GiB", "disk": "100GiB" } }),
        );
        let files = files.expect("the files");
        let machine = files.lockets[&Name::from_static("fixture")].hosts[&MAC]
            .machine
            .clone();
        let stated = Machine {
            provider: HYPERVISOR,
            account: "exeter".to_owned(),
            settings: "{ memory = 12884901888, disk = 107374182400 }".to_owned(),
        };
        assert_eq!(machine, Some(stated));
    }

    #[test]
    fn a_guests_other_key_is_refused_by_name() {
        let refused = |machine| match guested(machine) {
            Err(Error::Value { key, message, .. }) => Some((key, message)),
            _ => None,
        };
        let key = "hosts.mac.machine.hypervisor".to_owned();
        let unknown = refused(json!({ "hypervisor": {
            "host": "exeter", "memory": "12GiB", "disk": "100GiB", "home": true
        } }));
        let missing = refused(json!({ "hypervisor": { "host": "exeter", "memory": "12GiB" } }));
        let account = refused(json!({ "hypervisor": {
            "host": "exeter", "account": "exeter", "memory": "12GiB", "disk": "100GiB"
        } }));
        assert_eq!(unknown.as_ref().map(|(at, _)| at), Some(&key));
        assert!(unknown.is_some_and(|(_, message)| message.contains("`home`")));
        assert!(missing.is_some_and(|(_, message)| message.contains("`disk`")));
        assert!(account.is_some_and(|(_, message)| message.contains("`account`")));
    }
}
