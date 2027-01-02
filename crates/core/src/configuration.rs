use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    str::FromStr,
};

use derive_more::Display;
use serde::{Deserialize, Serialize};

use crate::{Digest, Encoded, Encrypted, Event, PublicKey, Record, Signed};

/// The desired state of a locket.
///
/// It is published as a [`Signed<Configuration>`]. A host or an app that it does not contain is
/// removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Configuration {
    /// One more than that of the deployed configuration.
    pub number: u64,
    /// The hosts.
    pub hosts: BTreeMap<HostName, System>,
    /// The [`Declared`] state, which a host decodes with the release that it runs.
    pub declared: Encoded,
    /// The Git commit of the configuration.
    pub commit: String,
}

impl Record for Signed<Configuration> {
    const TYPE: &'static str = "configuration@1";
}

impl Configuration {
    // r[key.authority]
    /// Returns the configuration that `event` publishes, if it is valid: it has a signature of the
    /// key of `locket`, and a greater number than `last`, that of the current configuration.
    #[must_use]
    pub fn accept(event: &Event, locket: &PublicKey, last: u64) -> Option<Self> {
        let signed = event.decode::<Signed<Self>>().ok()??;
        signed.verify(locket).ok().filter(|configuration| configuration.number > last)
    }
}

/// The desired state of a host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct System {
    /// The public key of the host, which is its iroh endpoint ID.
    pub id: PublicKey,
    /// The store path of the NixOS or nix-darwin system.
    pub path: PathBuf,
    /// The store paths of a public cache that the archives reference, or `path` if it is in one.
    pub cached: Vec<PathBuf>,
    /// The store paths of the closure that no public cache contains, each after those that it
    /// references.
    pub archives: Vec<Archive>,
    /// The secrets by their path below `/run/secrets`, encrypted for the host.
    pub secrets: BTreeMap<String, Encrypted>,
}

/// A store path and its contents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    /// The store path.
    pub path: PathBuf,
    /// The path in the format of `nix-store --export`.
    pub contents: Digest,
}

// r[declared.append]
/// The part of the desired state that the running release reads.
///
/// A new field is the last one: a host decodes the first configuration of a release with the one
/// before it, which ignores what follows its own fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declared {
    /// The apps.
    pub apps: BTreeMap<AppName, App>,
    /// The hosts that accept connections from outside the locket.
    pub public: BTreeSet<HostName>,
    /// What answers web requests, by the addresses, such as `example.org/blog`.
    pub routes: BTreeMap<String, Route>,
    /// The hosts that copy the storage of the log.
    pub mirrors: BTreeSet<HostName>,
}

impl Declared {
    /// Returns the domains of the addresses that are not private, and what answers there.
    pub fn domains(&self) -> impl Iterator<Item = (&str, &Target)> {
        let routes = self.routes.iter().filter(|(address, _)| !is_private(address));
        routes.filter_map(|(address, route)| Some((address.split('/').next()?, &route.target)))
    }
}

/// What answers the web requests to an address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    /// The hosts that can answer.
    pub hosts: BTreeSet<HostName>,
    /// What answers on each of them.
    pub target: Target,
}

/// What answers web requests on a host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// An app.
    App(AppName),
    /// A service of a module, at this port of the loopback address.
    Port(u16),
    /// A service of a module that has its own certificate, at this port of the loopback address. It
    /// receives every connection with TLS for the domain.
    Tls(u16),
}

/// Returns whether only the programs of a host can reach `address`: its domain is `localhost` or
/// below it.
#[must_use]
pub fn is_private(address: &str) -> bool {
    let top = address.split('/').next().and_then(|domain| domain.rsplit('.').next());
    top.is_some_and(|top| top.eq_ignore_ascii_case("localhost"))
}

/// The desired state of an app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    /// The hosts that run the app.
    pub hosts: BTreeSet<HostName>,
    /// The WebAssembly component.
    pub component: Digest,
    /// The arguments of its parameters by their names, and the `address` of a web handler.
    pub arguments: BTreeMap<String, Argument>,
}

/// The argument of a parameter of an app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Argument {
    /// A text.
    Setting(String),
    /// An account at an external service.
    Account {
        /// The origin of the service, such as `https://api.example.org`.
        origin: String,
        /// The bearer token, encrypted for each host of the app.
        token: BTreeMap<HostName, Encrypted>,
    },
    /// The host on which the app runs programs as root.
    Root(HostName),
}

macro_rules! names {
    ($($(#[$doc:meta])* $name:ident),*) => {$(
        $(#[$doc])*
        ///
        /// It consists of 1 to 63 lowercase letters, digits and hyphens, and does not start or end
        /// with a hyphen.
        #[derive(
            Clone, Debug, Display, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl TryFrom<String> for $name {
            type Error = InvalidName;

            fn try_from(name: String) -> Result<Self, InvalidName> {
                let valid = (1..=63).contains(&name.len())
                    && name.bytes().all(|it| matches!(it, b'a'..=b'z' | b'0'..=b'9' | b'-'))
                    && !name.starts_with('-')
                    && !name.ends_with('-');
                if valid { Ok(Self(name)) } else { Err(InvalidName(name)) }
            }
        }

        impl FromStr for $name {
            type Err = InvalidName;

            fn from_str(name: &str) -> Result<Self, InvalidName> {
                name.to_owned().try_into()
            }
        }
    )*};
}

names! {
    /// The name of a host.
    HostName,
    /// The name of an app.
    AppName
}

/// An error returned when a text is not the name of a host or an app.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a name of lowercase letters, digits and hyphens")]
pub struct InvalidName(String);
