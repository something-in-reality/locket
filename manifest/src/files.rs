//! The locket's files as types: `locket.toml` or each `chain/<name>.toml` as nix read it, the
//! accounts under `accounts/`, and the names of the sealed files.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use identity::RelayUrl;
use schema::Name;
use schema::declaration::{Machine, Platform};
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
    /// The provider that makes its machine, the account it makes it in, and its settings for it;
    /// `None` for a machine a person brings.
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
    pub hostnames: Vec<String>,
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
    relay: Option<String>,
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

/// Reads a host's `machine`: one provider, its `account`, and the rest of its table, its
/// settings, kept as the text of a TOML inline table.
fn machine<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Machine>, D::Error> {
    let stated = BTreeMap::<Name, toml::Table>::deserialize(deserializer)?;
    let mut providers = stated.into_iter();
    let (Some((provider, mut settings)), None) = (providers.next(), providers.next()) else {
        return Err(de::Error::custom("expected one vendor and its settings"));
    };
    let account = match settings.remove(ACCOUNT) {
        Some(toml::Value::String(account)) => account,
        _ => {
            return Err(de::Error::custom(format!(
                "expected `{ACCOUNT}`, the account of `{provider}` that makes the machine"
            )));
        }
    };
    Ok(Some(Machine {
        provider,
        account,
        settings: toml::Value::Table(settings).to_string(),
    }))
}

/// The key of a machine's table that names its account.
const ACCOUNT: &str = "account";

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
pub(crate) mod tests {
    use super::*;

    /// `locket.toml` as the design states it.
    pub(crate) const LOCKET: &str = r#"
        [locket]
        name = "home"
        relay = "relay.example.org"

        [hosts.exeter]
        platform = "aarch64-linux"
        machine = { google-cloud = { account = "acme", zone = "australia-southeast1-b", machine-type = "c4a-standard-1" } }
        roles = ["log", "object", "edge"]
        modules = ["base", "mail-server/stalwart"]
        users = ["dyl"]

        [hosts.laptop]
        platform = "aarch64-darwin"
        roles = ["builder"]
        modules = ["base"]
        users = ["dyl"]

        [apps.site]
        source = "github:example/site"
        hosts = ["exeter"]
        hostnames = ["example.org"]
    "#;

    /// Returns each of `files`, each a locket's file's path in the directory with its text, as
    /// nix reads it: by the name of `[locket] name`, or the stem of a chain's file.
    pub(crate) fn read(files: &[(&str, &str)]) -> BTreeMap<String, Read> {
        files
            .iter()
            .map(|&(file, text)| {
                let stated: serde_json::Value = toml::from_str(text).expect("TOML");
                let name = match file.strip_prefix("chain/") {
                    Some(stem) => stem.trim_end_matches(".toml").to_owned(),
                    None => stated["locket"]["name"]
                        .as_str()
                        .expect("a name")
                        .to_owned(),
                };
                let file = file.to_owned();
                (name, Read { file, stated })
            })
            .collect()
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    #[test]
    fn locket_toml_parses_to_what_it_states() {
        let files = Files::parse(
            &read(&[(Files::LOCKET, LOCKET)]),
            [
                ("accounts/cloudflare/example.org.toml", "settings = {}"),
                ("accounts/google-cloud/acme.toml", ""),
            ],
            ["accounts/cloudflare/token.secret"],
        )
        .expect("the files");
        let locket = files.locket(None).expect("the one locket");
        assert_eq!(locket.name, name("home"));
        let relay = locket.relay.as_ref().map(|relay| relay.as_str());
        assert_eq!(relay, Some("https://relay.example.org/"));
        assert_eq!(
            locket.with(Role::Log).collect::<Vec<_>>(),
            [&name("exeter")]
        );
        let exeter = &locket.hosts[&name("exeter")];
        assert_eq!(exeter.platform, Platform::Aarch64Linux);
        assert_eq!(
            exeter
                .machine
                .as_ref()
                .map(|machine| (machine.provider.as_str(), machine.account.as_str())),
            Some(("google-cloud", "acme"))
        );
        assert_eq!(
            exeter.modules,
            [
                "base".parse::<Part>().expect("a module"),
                "mail-server/stalwart".parse().expect("a part"),
            ]
        );
        assert_eq!(locket.hosts[&name("laptop")].roles, [Role::Builder].into());
        assert_eq!(locket.apps[&name("site")].hostnames, ["example.org"]);
        let cloudflare = &files.accounts[&name("cloudflare")];
        assert_eq!(cloudflare.keys().collect::<Vec<_>>(), ["example.org"]);
        assert!(files.sealed.contains(&SecretFile::Token {
            vendor: name("cloudflare")
        }));
    }

    // A chain's lockets are named by their files' stems; a chain's file that states a name is
    // refused, and so is `locket.toml` beside a chain.
    #[test]
    fn a_chain_s_locket_is_named_by_its_file() {
        let host =
            "[hosts.exeter]\nplatform = \"x86_64-linux\"\nroles = []\nmodules = []\nusers = []";
        let chain = read(&[("chain/one.toml", host), ("chain/two.toml", host)]);
        let files = Files::parse(&chain, [], []).expect("the chain");
        assert_eq!(files.lockets.keys().collect::<Vec<_>>(), ["one", "two"]);
        assert!(matches!(files.locket(None), Err(Error::Several(_))));
        let named = format!("[locket]\nname = \"one\"\n{host}");
        let mut stating = read(&[("chain/one.toml", named.as_str())]);
        assert!(matches!(
            Files::parse(&stating, [], []),
            Err(Error::Named(_))
        ));
        stating.extend(read(&[(Files::LOCKET, LOCKET)]));
        assert!(matches!(
            Files::parse(&stating, [], []),
            Err(Error::Lockets)
        ));
    }

    #[test]
    fn a_key_the_file_does_not_know_is_refused_with_its_path() {
        let text = "[locket]\nname = \"home\"\n[hosts.exeter]\nplatform = \"aarch64-linux\"\n\
                    roles = []\nmodules = []\nusers = []\nsize = 1";
        match Files::parse(&read(&[(Files::LOCKET, text)]), [], []) {
            Err(Error::Value { key, message, .. }) => assert!(
                key.starts_with("hosts.exeter") && message.starts_with("unknown field `"),
                "{key}: {message}"
            ),
            other => panic!("{other:?}"),
        }
    }

    /// Returns `locket.toml` of the host `exeter`, whose `machine` is `machine`.
    fn machined(machine: &str) -> String {
        format!(
            "[locket]\nname = \"home\"\n[hosts.exeter]\nplatform = \"aarch64-linux\"\n\
             roles = []\nmodules = []\nusers = []\nmachine = {machine}"
        )
    }

    /// The file of the account `acme` of Google Cloud.
    const ACME: (&str, &str) = ("accounts/google-cloud/acme.toml", "");

    // A machine's table is kept as the file states it, less its account, whatever its values,
    // for its vendor alone to read.
    #[test]
    fn a_machine_s_table_is_kept_as_its_file_states_it() {
        let text = machined(
            "{ google-cloud = { zone = \"us-central1-a\", account = \"acme\", disk = \"50GiB\", \
             snapshots = { every = \"1d\", keep = \"14d\" }, cores = 4 } }",
        );
        let files =
            Files::parse(&read(&[(Files::LOCKET, text.as_str())]), [ACME], []).expect("the files");
        let machine = files.locket(None).expect("the locket").hosts[&name("exeter")]
            .machine
            .clone()
            .expect("a machine");
        assert_eq!(machine.provider, name("google-cloud"));
        assert_eq!(machine.account, "acme");
        let inline = |table: &str| -> toml::Table {
            format!("settings = {table}")
                .parse()
                .expect("an inline TOML table")
        };
        let stated = "{ zone = \"us-central1-a\", disk = \"50GiB\", \
                      snapshots = { every = \"1d\", keep = \"14d\" }, cores = 4 }";
        assert_eq!(inline(&machine.settings), inline(stated));
    }

    // A machine is one vendor and its table, which names its account: none, several, a
    // vendor's value that is no table, or a table with no account is refused.
    #[test]
    fn a_machine_is_one_vendor_and_its_table() {
        for machine in [
            "{}",
            "{ google-cloud = { account = \"acme\" }, hypervisor = { account = \"acme\" } }",
            "{ google-cloud = \"us-central1-a\" }",
            "{ google-cloud = { zone = \"us-central1-a\" } }",
            "{ google-cloud = { account = 1 } }",
        ] {
            let text = machined(machine);
            let refused = Files::parse(&read(&[(Files::LOCKET, text.as_str())]), [ACME], []);
            assert!(
                matches!(&refused, Err(Error::Value { key, .. }) if key.starts_with("hosts.exeter")),
                "{machine}: {refused:?}"
            );
        }
    }

    // A machine's account is a file of its vendor's under `accounts/`, or a host of its locket;
    // any other is refused.
    #[test]
    fn a_machine_s_account_is_a_file_of_its_vendor_s_or_a_host() {
        let parse = |machine: &str| {
            let text = machined(machine);
            Files::parse(&read(&[(Files::LOCKET, text.as_str())]), [ACME], [])
        };
        assert!(parse("{ google-cloud = { account = \"acme\" } }").is_ok());
        assert!(parse("{ hypervisor = { account = \"exeter\" } }").is_ok());
        for unaccounted in [
            "{ google-cloud = { account = \"other\" } }",
            "{ hypervisor = { account = \"acme\" } }",
        ] {
            let refused = parse(unaccounted);
            assert!(
                matches!(&refused, Err(Error::Unaccounted { host, .. }) if host.as_str() == "exeter"),
                "{unaccounted}: {refused:?}"
            );
        }
    }

    #[test]
    fn a_module_entry_takes_one_part_or_each_part_of_its_module() {
        let (base, mail, stalwart, relay) =
            (name("base"), name("mail"), name("stalwart"), name("relay"));
        let module: Part = "mail".parse().expect("a module");
        assert!(module.takes(&mail, &stalwart) && module.takes(&mail, &relay));
        let part: Part = "mail/stalwart".parse().expect("a part");
        assert!(part.takes(&mail, &stalwart) && !part.takes(&mail, &relay));
        assert!(!part.takes(&base, &stalwart));
        assert!("mail/stalwart/x".parse::<Part>().is_err());
    }
}
