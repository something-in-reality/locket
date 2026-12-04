//! [`Config`], the runner's configuration: every app of the host and what each is granted.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use client::identity::Name;
use client::log::{Prefix, Topic};
use serde::Deserialize;

use crate::error::{Error, Result};

/// The runner's configuration, a TOML file of the host's system: each app by name.
///
/// # Examples
///
/// ```
/// use runner::{Config, Outgoing};
///
/// let config: Config = r#"
///     [apps.site]
///     component = "/nix/store/site/component.wasm"
///     ingress = ["www.example.com"]
///     watch = ["entries", "other/notes"]
///     read = ["other"]
///     outgoing = ["http"]
///     config = { greeting = "hello" }
/// "#.parse()?;
/// let site = &config.apps["site"];
/// assert_eq!(site.watch[1].as_str(), "other/notes");
/// assert!(site.outgoing.contains(&Outgoing::Http));
/// assert!(r#"
///     [apps.site]
///     component = "/c.wasm"
///     watch = ["other/notes"]
/// "#.parse::<Config>().is_err());
/// # Ok::<(), runner::Error>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The apps, by name.
    pub apps: BTreeMap<Name, App>,
}

/// An app: its component and what it is granted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// The component's file.
    pub component: PathBuf,
    /// The host names its `wasi:http/handler` answers.
    pub ingress: BTreeSet<String>,
    /// The settings `wasi:config/store` gives it.
    pub config: BTreeMap<String, String>,
    /// The runner's credentials `wasi:config/store` gives it, each under its name.
    pub secrets: BTreeSet<String>,
    /// The topics of the buckets its `wasi:keyvalue/watcher` is handed, its own or ones it reads.
    pub watch: Vec<Topic>,
    /// The prefixes of other units and apps whose topics it opens as buckets, read-only.
    pub read: BTreeSet<Prefix>,
    /// The ways out it is granted.
    pub outgoing: BTreeSet<Outgoing>,
    /// The largest linear memory of an instance, in bytes.
    pub memory: usize,
}

/// The bucket the empty identifier names, as `wasmtime serve` opens it.
const DEFAULT: &str = "default";

/// A way out of the runner an app is granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outgoing {
    /// `wasi:http/client`: HTTP and HTTPS requests to any host.
    Http,
    /// `wasi:sockets`: the host's network.
    Sockets,
}

impl fmt::Display for Outgoing {
    /// Writes the grant as `outgoing` states it: `http` or `sockets`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Outgoing::Http => "http",
            Outgoing::Sockets => "sockets",
        })
    }
}

impl Config {
    /// Reads the configuration at `path`.
    ///
    /// # Errors
    ///
    /// [`Error::Read`] if the file cannot be read, and the errors of [`Config::from_str`].
    pub fn read(path: impl AsRef<Path>) -> Result<Config> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|source| Error::Read {
            path: path.to_owned(),
            source,
        })?;
        text.parse()
    }
}

impl App {
    /// Returns the topic bucket `identifier` of app `app` names, and whether the app writes it:
    /// `<app>/<identifier>`, written; `<app>/default` for the empty identifier; or an identifier
    /// with a `/` as the topic itself, read where [`App::read`] holds it. `None` where the app
    /// opens no such bucket.
    pub(crate) fn bucket(&self, app: &Name, identifier: &str) -> Option<(Topic, Access)> {
        if identifier.contains('/') {
            let topic: Topic = identifier.parse().ok()?;
            let read = self.read.iter().any(|prefix| prefix.contains(&topic));
            read.then_some((topic, Access::Read))
        } else {
            let bucket = if identifier.is_empty() {
                DEFAULT
            } else {
                identifier
            };
            let topic = format!("{app}/{bucket}").parse().ok()?;
            Some((topic, Access::Write))
        }
    }
}

/// What an app may do with a bucket it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Read it.
    Read,
    /// Read and write it.
    Write,
}

/// The configuration as the file states it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    #[serde(default)]
    apps: BTreeMap<Name, StatedApp>,
}

/// An app as the file states it, its buckets by their identifiers.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatedApp {
    component: PathBuf,
    #[serde(default)]
    ingress: BTreeSet<String>,
    #[serde(default)]
    config: BTreeMap<String, String>,
    #[serde(default)]
    secrets: BTreeSet<String>,
    #[serde(default)]
    watch: BTreeSet<String>,
    #[serde(default)]
    read: BTreeSet<Prefix>,
    #[serde(default)]
    outgoing: BTreeSet<Outgoing>,
    memory: Option<usize>,
}

impl FromStr for Config {
    type Err = Error;

    /// Parses a configuration and resolves each app's watched buckets to their topics.
    ///
    /// # Errors
    ///
    /// [`Error::Parse`] if the text is no configuration; [`Error::Bucket`] if a watched bucket is
    /// no bucket the app opens; [`Error::Secret`] if a secret's name is a setting's; and
    /// [`Error::Ingress`] if two apps answer one host name.
    fn from_str(text: &str) -> Result<Config> {
        let stated: Stated = toml::from_str(text).map_err(Error::Parse)?;
        let mut apps = BTreeMap::new();
        for (name, stated) in stated.apps {
            let mut app = App {
                component: stated.component,
                ingress: stated.ingress,
                config: stated.config,
                secrets: stated.secrets,
                watch: Vec::new(),
                read: stated.read,
                outgoing: stated.outgoing,
                memory: stated.memory.unwrap_or(crate::MEMORY),
            };
            for bucket in &stated.watch {
                let (topic, _) = app.bucket(&name, bucket).ok_or_else(|| Error::Bucket {
                    app: name.clone(),
                    bucket: bucket.clone(),
                })?;
                app.watch.push(topic);
            }
            if let Some(secret) = app.secrets.iter().find(|s| app.config.contains_key(*s)) {
                return Err(Error::Secret {
                    app: name,
                    name: secret.clone(),
                });
            }
            apps.insert(name, app);
        }
        let config = Config { apps };
        let mut answered = BTreeSet::new();
        let names = config.apps.values().flat_map(|app| &app.ingress);
        if let Some(name) = names.into_iter().find(|name| !answered.insert(*name)) {
            return Err(Error::Ingress { name: name.clone() });
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    // An app's own bucket is its topic and written; another prefix's is read where granted and
    // refused otherwise; an identifier that is no path of names is no bucket.
    #[test]
    fn a_bucket_is_a_topic_by_the_apps_grant() {
        let config: Config = r#"
            [apps.two]
            component = "/c.wasm"
            read = ["one"]
        "#
        .parse()
        .expect("a configuration");
        let two = &config.apps[&name("two")];
        let bucket = |identifier| two.bucket(&name("two"), identifier);
        let topic = |text: &str| text.parse::<Topic>().expect("a topic");
        assert_eq!(bucket("notes"), Some((topic("two/notes"), Access::Write)));
        assert_eq!(bucket(""), Some((topic("two/default"), Access::Write)));
        assert_eq!(
            bucket("one/notes"),
            Some((topic("one/notes"), Access::Read))
        );
        assert_eq!(bucket("three/notes"), None);
        assert_eq!(bucket("Notes"), None);
        assert_eq!(bucket("one//notes"), None);
    }

    // Two apps answering one name, a secret named as a setting, and an unknown key are refused.
    #[test]
    fn refuses_conflicting_apps() {
        let twice = r#"
            [apps.one]
            component = "/one.wasm"
            ingress = ["www.example.com"]
            [apps.two]
            component = "/two.wasm"
            ingress = ["www.example.com"]
        "#;
        assert!(matches!(
            twice.parse::<Config>(),
            Err(Error::Ingress { .. })
        ));
        let secret = r#"
            [apps.one]
            component = "/one.wasm"
            config = { token = "a" }
            secrets = ["token"]
        "#;
        assert!(matches!(
            secret.parse::<Config>(),
            Err(Error::Secret { .. })
        ));
        let unknown = "[apps.one]\ncomponent = \"/one.wasm\"\ndomain = \"a\"";
        assert!(matches!(unknown.parse::<Config>(), Err(Error::Parse(_))));
    }
}
