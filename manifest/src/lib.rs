//! `locket.toml`: a locket's hosts and components as stated.
//!
//! The file names the locket, each host and each component. Every value is stated; a key left out
//! holds nothing, and [`MEMORY`] where a component states no `memory`.
//!
//! ```toml
//! name = "home"
//!
//! [hosts.exeter]
//! platform = "aarch64-linux"
//! modules = ["base", "mail-server"]
//! machine = { google-cloud = { zone = "australia-southeast1-b", type = "c4a-standard-1" } }
//!
//! [hosts.laptop]
//! platform = "aarch64-darwin"           # no `modules`: a host locket does not switch
//!
//! [components.log]
//! hosts = ["exeter"]
//! grants = { state = true }
//!
//! [components.cloudflare]
//! hosts = "operator"
//! secrets = ["token"]                   # accounts/cloudflare/token.secret
//!
//! [components.site]
//! source = "site"                       # the input `site` of the locket's flake
//! hosts = ["exeter"]
//! names = ["example.org"]
//! access = ["public"]                   # `public`, an address, or `@` and a domain
//! memory = "64 MiB"
//! settings = { greeting = "hello" }
//! [components.site.grants]
//! filesystem = { "/var/lib/site" = "read" }
//! sockets = { listen = [8080], connect = ["127.0.0.1:5432"] }
//! http = ["api.example.org"]
//! proc = ["git"]
//! key = true
//! ```
//!
//! A host's `modules` name directories of the locket's `modules/`, which its flake evaluates; a
//! host with no `modules` is one locket does not switch. Its `machine` names the component that
//! makes it and that component's settings for it. A component's `source` names an input of the
//! locket's flake, whose `packages.<system>.default` builds it; one of locket's own components
//! states none. Its `secrets` are sealed files of the locket's directory ([`secret`]), each read
//! as the setting of its name.

use std::collections::BTreeMap;
use std::fmt;

use bytesize::ByteSize;
use identity::Name;
use locket::declaration::{Access, Grants, Hosts, Machine, Mode, Platform, Sockets};
use serde::Deserialize;
use serde::de::{self, Deserializer, SeqAccess, Visitor};

/// The memory of a component that states none: all a 32-bit linear memory addresses.
pub const MEMORY: u64 = 1 << 32;

/// A locket's `locket.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The locket's name, under which the key derives the locket's seed.
    pub name: Name,
    /// Each host, by name.
    #[serde(default)]
    pub hosts: BTreeMap<Name, Host>,
    /// Each component, by name.
    #[serde(default)]
    pub components: BTreeMap<Name, Component>,
}

/// A host as `locket.toml` states it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// What it runs on.
    #[serde(deserialize_with = "platform")]
    pub platform: Platform,
    /// The modules its system is evaluated from, by their directories in `modules/`; `None` for
    /// a host locket does not switch.
    #[serde(default)]
    pub modules: Option<Vec<String>>,
    /// What makes its machine; `None` for a machine that exists.
    #[serde(default, deserialize_with = "machine")]
    pub machine: Option<Machine>,
}

/// A component as `locket.toml` states it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Stated")]
pub struct Component {
    /// The input of the locket's flake that builds it; `None` for one of locket's own components.
    pub source: Option<String>,
    /// Where it runs.
    pub hosts: Hosts,
    /// The DNS names it serves.
    pub names: Vec<String>,
    /// Who may open those names.
    pub access: Vec<Access>,
    /// Its settings beside its secrets.
    pub settings: BTreeMap<String, String>,
    /// Its secrets, each a setting of its name read from a sealed file ([`secret`]).
    pub secrets: Vec<Name>,
    /// What its WASI imports and `proc` reach.
    pub grants: Grants,
    /// The most memory an instance of it holds, in bytes.
    pub memory: u64,
}

/// Why a text is not a `locket.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The text is not TOML.
    Syntax {
        /// The line, from 1, the parse stopped at.
        line: usize,
        /// What the parse refused.
        message: String,
    },
    /// A key holds what its grammar refuses.
    Value {
        /// The key, as `hosts.exeter.platform`; `None` for the file's top level.
        key: Option<String>,
        /// What the grammar expects, and what the key holds.
        message: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Syntax { line, message } => write!(f, "invalid TOML at line {line}: {message}"),
            Error::Value {
                key: Some(key),
                message,
            } => write!(f, "invalid `{key}`: {message}"),
            Error::Value { key: None, message } => write!(f, "invalid `locket.toml`: {message}"),
        }
    }
}

impl std::error::Error for Error {}

impl Manifest {
    /// The file's name in a locket's directory.
    pub const FILE: &'static str = "locket.toml";

    /// Parses the text of a `locket.toml`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Syntax`] for text that is not TOML, and [`Error::Value`] naming the first
    /// key whose value the grammar refuses.
    ///
    /// # Examples
    ///
    /// ```
    /// let manifest = locket_manifest::Manifest::parse(
    ///     "name = \"home\"\n[hosts.exeter]\nplatform = \"aarch64-linux\"\n",
    /// )?;
    /// assert_eq!(manifest.name.as_str(), "home");
    ///
    /// let refused = locket_manifest::Manifest::parse(
    ///     "name = \"home\"\n[hosts.exeter]\nplatform = \"arm\"\n",
    /// );
    /// assert!(refused.unwrap_err().to_string().starts_with("invalid `hosts.exeter.platform`"));
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    pub fn parse(text: &str) -> Result<Manifest, Error> {
        let deserializer = toml::Deserializer::parse(text).map_err(|error| Error::Syntax {
            line: line(text, &error),
            message: error.message().to_owned(),
        })?;
        serde_path_to_error::deserialize(deserializer).map_err(|error| {
            let path = error.path().to_string();
            Error::Value {
                key: (path != ".").then_some(path),
                message: error.inner().message().to_owned(),
            }
        })
    }

    /// Returns the components that run in an operator's `locket` process, by name.
    pub fn operator(&self) -> impl Iterator<Item = (&Name, &Component)> {
        self.components
            .iter()
            .filter(|(_, component)| component.hosts == Hosts::Operator)
    }
}

/// Returns the path, in the locket's directory, of the sealed file that holds `component`'s
/// secret `secret`: `accounts/<component>/<secret>.secret`.
///
/// The file holds the secret sealed under the key, the root seed, with this path as its one part
/// of associated data, in the encoding of `identity::Sealed`.
///
/// # Examples
///
/// ```
/// let path = locket_manifest::secret(&"cloudflare".parse()?, &"token".parse()?);
/// assert_eq!(path, "accounts/cloudflare/token.secret");
/// # Ok::<(), identity::Error>(())
/// ```
pub fn secret(component: &Name, secret: &Name) -> String {
    format!("accounts/{component}/{secret}.secret")
}

/// Returns the line, from 1, where `error` points into `text`.
fn line(text: &str, error: &toml::de::Error) -> usize {
    let start = error.span().map_or(0, |span| span.start);
    text.as_bytes()[..start.min(text.len())]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1
}

/// A component as the file states it, before its secrets are checked against its settings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    #[serde(default)]
    source: Option<String>,
    #[serde(deserialize_with = "hosts")]
    hosts: Hosts,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    access: Vec<StatedAccess>,
    #[serde(default)]
    settings: BTreeMap<String, String>,
    #[serde(default)]
    secrets: Vec<Name>,
    #[serde(default)]
    grants: StatedGrants,
    #[serde(default, deserialize_with = "memory")]
    memory: Option<u64>,
}

impl TryFrom<Stated> for Component {
    type Error = String;

    fn try_from(stated: Stated) -> Result<Component, String> {
        if let Some(both) = stated
            .secrets
            .iter()
            .find(|name| stated.settings.contains_key(name.as_str()))
        {
            return Err(format!("`{both}` is both a setting and a secret"));
        }
        let StatedGrants {
            filesystem,
            state,
            sockets,
            http,
            proc,
            key,
        } = stated.grants;
        Ok(Component {
            source: stated.source,
            hosts: stated.hosts,
            names: stated.names,
            access: stated
                .access
                .into_iter()
                .map(|StatedAccess(access)| access)
                .collect(),
            settings: stated.settings,
            secrets: stated.secrets,
            grants: Grants {
                filesystem: filesystem
                    .into_iter()
                    .map(|(path, mode)| (path, Mode::from(mode)))
                    .collect(),
                state,
                sockets: Sockets {
                    listen: sockets.listen,
                    connect: sockets.connect,
                },
                http,
                proc,
                key,
            },
            memory: stated.memory.unwrap_or(MEMORY),
        })
    }
}

/// [`Grants`] as the file states them.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StatedGrants {
    filesystem: BTreeMap<String, StatedMode>,
    state: bool,
    sockets: StatedSockets,
    http: Vec<String>,
    proc: Vec<String>,
    key: bool,
}

/// [`Sockets`] as the file states them.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StatedSockets {
    listen: Vec<u16>,
    connect: Vec<String>,
}

/// [`Mode`] as the file states it: `read` or `write`.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum StatedMode {
    Read,
    Write,
}

impl From<StatedMode> for Mode {
    fn from(mode: StatedMode) -> Mode {
        match mode {
            StatedMode::Read => Mode::Read,
            StatedMode::Write => Mode::Write,
        }
    }
}

/// [`Access`] as the file states it: `public`, an address, or `@` and a domain.
#[derive(Deserialize)]
#[serde(try_from = "String")]
struct StatedAccess(Access);

impl TryFrom<String> for StatedAccess {
    type Error = String;

    fn try_from(text: String) -> Result<StatedAccess, String> {
        let access = match text.split_once('@') {
            None if text == "public" => Access::Public,
            Some(("", domain)) if !domain.is_empty() => Access::Domain(domain.into()),
            Some((local, domain)) if !local.is_empty() && !domain.is_empty() => {
                Access::Address(text)
            }
            _ => {
                return Err(format!(
                    "expected `public`, an address or `@` and a domain, found `{text}`"
                ));
            }
        };
        Ok(StatedAccess(access))
    }
}

/// Reads a [`Platform`] by its name in nix.
fn platform<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Platform, D::Error> {
    const PLATFORMS: [Platform; 3] = [
        Platform::Aarch64Linux,
        Platform::X86_64Linux,
        Platform::Aarch64Darwin,
    ];
    let name = String::deserialize(deserializer)?;
    PLATFORMS
        .into_iter()
        .find(|platform| platform.as_str() == name)
        .ok_or_else(|| {
            de::Error::custom(format!(
                "expected `aarch64-linux`, `x86_64-linux` or `aarch64-darwin`, found `{name}`"
            ))
        })
}

/// Reads a host's `machine`: one provider, and its settings.
fn machine<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Machine>, D::Error> {
    let stated = BTreeMap::<String, BTreeMap<String, String>>::deserialize(deserializer)?;
    let mut providers = stated.into_iter();
    match (providers.next(), providers.next()) {
        (Some((provider, settings)), None) => Ok(Some(Machine { provider, settings })),
        _ => Err(de::Error::custom("expected one provider and its settings")),
    }
}

/// Reads a component's `hosts`: a list of hosts, or `operator`.
fn hosts<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Hosts, D::Error> {
    struct HostsVisitor;

    impl<'de> Visitor<'de> for HostsVisitor {
        type Value = Hosts;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a list of hosts or `operator`")
        }

        fn visit_str<E: de::Error>(self, text: &str) -> Result<Hosts, E> {
            match text {
                "operator" => Ok(Hosts::Operator),
                _ => Err(E::invalid_value(de::Unexpected::Str(text), &self)),
            }
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Hosts, A::Error> {
            let mut hosts = Vec::new();
            while let Some(host) = seq.next_element()? {
                hosts.push(host);
            }
            Ok(Hosts::Named(hosts))
        }
    }

    deserializer.deserialize_any(HostsVisitor)
}

/// Reads a component's `memory`: a size, as `64 MiB`.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let text = String::deserialize(deserializer)?;
    let size: ByteSize = text
        .parse()
        .map_err(|_| de::Error::custom(format!("expected a size, as `64 MiB`, found `{text}`")))?;
    Ok(Some(size.as_u64()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
        name = "home"

        [hosts.exeter]
        platform = "aarch64-linux"
        modules = ["base", "mail-server"]
        machine = { google-cloud = { zone = "australia-southeast1-b", type = "c4a-standard-1" } }

        [hosts.laptop]
        platform = "aarch64-darwin"

        [components.log]
        hosts = ["exeter"]
        grants = { state = true }

        [components.cloudflare]
        hosts = "operator"
        secrets = ["token"]

        [components.site]
        source = "site"
        hosts = ["exeter"]
        names = ["example.org"]
        access = ["public", "alice@example.org", "@example.com"]
        memory = "64 MiB"
        settings = { greeting = "hello" }
        [components.site.grants]
        filesystem = { "/var/lib/site" = "read" }
        sockets = { listen = [8080], connect = ["127.0.0.1:5432"] }
        http = ["api.example.org"]
        proc = ["git"]
        key = true
    "#;

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn refusal(text: &str) -> String {
        Manifest::parse(text).expect_err("a refusal").to_string()
    }

    #[test]
    fn example_parses_in_full() {
        let manifest = Manifest::parse(EXAMPLE).expect("the example");
        let exeter = &manifest.hosts[&name("exeter")];
        assert_eq!(exeter.platform, Platform::Aarch64Linux);
        assert_eq!(
            exeter.modules.as_deref(),
            Some(&["base".into(), "mail-server".into()][..])
        );
        let machine = exeter.machine.as_ref().expect("a machine");
        assert_eq!(machine.provider, "google-cloud");
        assert_eq!(machine.settings["type"], "c4a-standard-1");
        let laptop = &manifest.hosts[&name("laptop")];
        assert_eq!(
            (laptop.modules.as_ref(), laptop.machine.as_ref()),
            (None, None)
        );

        let log = &manifest.components[&name("log")];
        assert_eq!(log.hosts, Hosts::Named(vec!["exeter".into()]));
        assert_eq!(
            log.grants,
            Grants {
                state: true,
                ..Grants::default()
            }
        );
        assert_eq!(log.memory, MEMORY);

        let site = &manifest.components[&name("site")];
        assert_eq!(site.source.as_deref(), Some("site"));
        assert_eq!(
            site.access,
            [
                Access::Public,
                Access::Address("alice@example.org".into()),
                Access::Domain("example.com".into()),
            ]
        );
        assert_eq!(site.memory, 64 << 20);
        assert_eq!(site.grants.filesystem["/var/lib/site"], Mode::Read);
        assert_eq!(site.grants.sockets.listen, [8080]);
        assert_eq!(site.grants.sockets.connect, ["127.0.0.1:5432"]);
        assert!(site.grants.key && !site.grants.state);

        let operator: Vec<_> = manifest.operator().map(|(name, _)| name.as_str()).collect();
        assert_eq!(operator, ["cloudflare"]);
        assert_eq!(
            manifest.components[&name("cloudflare")].secrets,
            [name("token")]
        );
    }

    #[test]
    fn refusal_names_the_key_and_what_it_expects() {
        let cases = [
            (
                "name = \"home\"\n[hosts.exeter]\nplatform = \"arm\"",
                "invalid `hosts.exeter.platform`: expected `aarch64-linux`, `x86_64-linux` or \
                 `aarch64-darwin`, found `arm`",
            ),
            (
                "name = \"home\"\n[components.a]\nhosts = \"everywhere\"",
                "invalid `components.a.hosts`: invalid value: string \"everywhere\", expected a \
                 list of hosts or `operator`",
            ),
            (
                "name = \"home\"\n[components.a]\nhosts = []\naccess = [\"anyone\"]",
                "invalid `components.a.access[0]`: expected `public`, an address or `@` and a \
                 domain, found `anyone`",
            ),
            (
                "name = \"home\"\n[components.a]\nhosts = []\nmemory = \"lots\"",
                "invalid `components.a.memory`: expected a size, as `64 MiB`, found `lots`",
            ),
            (
                "name = \"home\"\n[components.a]\nhosts = []\nsettings = { token = \"x\" }\n\
                 secrets = [\"token\"]",
                "invalid `components.a`: `token` is both a setting and a secret",
            ),
            (
                "name = \"home\"\n[hosts.a]\nplatform = \"x86_64-linux\"\n\
                 machine = { one = {}, two = {} }",
                "invalid `hosts.a.machine`: expected one provider and its settings",
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(refusal(text), expected);
        }
    }

    #[test]
    fn unknown_keys_and_names_out_of_grammar_are_refused() {
        let unknown = refusal("name = \"home\"\n[hosts.a]\nplatform = \"x86_64-linux\"\nsize = 1");
        assert!(unknown.starts_with("invalid `hosts.a"), "{unknown}");
        assert!(unknown.contains("unknown field `size`"), "{unknown}");
        let top = refusal("[hosts.a]\nplatform = \"x86_64-linux\"");
        assert_eq!(top, "invalid `locket.toml`: missing field `name`");
        let label = refusal("name = \"home\"\n[hosts.Exeter]\nplatform = \"x86_64-linux\"");
        assert!(
            label.starts_with("invalid `hosts.Exeter`: invalid `Exeter`"),
            "{label}"
        );
        let setting = refusal(
            "name = \"home\"\n[hosts.a]\nplatform = \"x86_64-linux\"\n\
                               machine = { p = { disk = 50 } }",
        );
        assert!(
            setting.starts_with("invalid `hosts.a.machine.p.disk`: invalid type"),
            "{setting}"
        );
    }

    #[test]
    fn syntax_error_names_its_line() {
        assert!(refusal("name = \"home\"\n[hosts\n").starts_with("invalid TOML at line 2: "));
    }
}
