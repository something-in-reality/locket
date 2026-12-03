//! [`accounts`], the owner's accounts in `accounts/`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use identity::{Name, Root, Seed};
use nix::FileSystemObject;
use nix::Platform;
use protocol::process::RekeyedSecret;
use provision::dns::{Content, Domain, Records};
use provision::google_cloud::{self, Architecture, Port, Protocol};
use provision::resend::Key;
use provision::{ACCOUNTS, Keys, Provider, Requirements};
use secrecy::SecretString;

use crate::error::{Error, Result};
use crate::host::{Host, Machine};
use crate::locket::Locket;
use crate::secret::{Secret, TOKEN};
use crate::tree;

/// The locket's hosts, which declare resources of the accounts, as [`accounts`] reads them
/// beside `accounts/`.
#[derive(Debug, Clone, Copy)]
pub enum Hosts<'a> {
    /// No locket: `accounts/` alone.
    Absent,
    /// A locket whose hosts did not evaluate: no project or zone, whose resources its hosts
    /// declare, is read.
    Unevaluated,
    /// A locket, evaluated.
    Evaluated {
        /// The locket.
        locket: &'a Locket,
        /// The records the `locket.dns` of its `[locket] modules` states.
        records: &'a Records,
        /// What each of its hosts requires of the accounts, by name.
        requirements: &'a BTreeMap<Name, Requirements>,
        /// The Resend domains each host's previous system sent from, each with its key rekeyed
        /// for the host.
        previous: &'a Previous,
    },
}

/// The Resend domains each host's previous system sent from, by host, each with the key it was
/// managed with, rekeyed for the host.
pub type Previous = BTreeMap<Name, BTreeMap<Domain, RekeyedSecret>>;

/// Returns the Google Cloud projects `directory` declares, each `accounts/google-cloud/<project>.toml`
/// by its stem, with the number the file states.
///
/// # Errors
///
/// - [`Error::Declared`] if a project's file is not UTF-8.
/// - [`Error::Provision`] if a project's file breaks its grammar.
pub(crate) fn projects(directory: &FileSystemObject) -> Result<BTreeMap<String, u64>> {
    let dir = Path::new(ACCOUNTS).join(Provider::GoogleCloud.to_string());
    let Some(FileSystemObject::Directory(entries)) = tree::within(directory, &dir) else {
        return Ok(BTreeMap::new());
    };
    let files = entries.iter().filter_map(|(name, object)| {
        let FileSystemObject::Regular { contents, .. } = object else {
            return None;
        };
        let project = name.to_str()?.strip_suffix(".toml")?;
        (!project.is_empty()).then_some((project, contents))
    });
    files
        .map(|(project, contents)| {
            let text = std::str::from_utf8(contents).map_err(|_| {
                Error::declared(format!(
                    "invalid `{}`: not UTF-8",
                    dir.join(format!("{project}.toml")).display()
                ))
            })?;
            Ok((project.to_owned(), google_cloud::number(project, text)?))
        })
        .collect()
}

/// Returns the accounts of `provider` that `directory` declares: the stem of each
/// `accounts/<provider>/<account>.toml`.
pub(crate) fn declared(directory: &FileSystemObject, provider: Provider) -> BTreeSet<String> {
    let dir = Path::new(ACCOUNTS).join(provider.to_string());
    let Some(FileSystemObject::Directory(entries)) = tree::within(directory, &dir) else {
        return BTreeSet::new();
    };
    entries
        .iter()
        .filter(|(_, object)| matches!(object, FileSystemObject::Regular { .. }))
        .filter_map(|(name, _)| name.to_str()?.strip_suffix(".toml"))
        .filter(|stem| !stem.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Reads the accounts `accounts/` declares in the declaration `infrastructure`, less what its
/// ignore files exclude, and opens each provider's client.
///
/// Each provider's directory holds its token, `token.secret`, opened under `root`, and its
/// accounts, each one file, `<account>.toml`. A declaration without `accounts/` declares no
/// account. A provider whose token cannot be opened as text is held with why.
///
/// The cloud hosts of `hosts`, once evaluated, declare their Google Cloud projects' resources,
/// each project read as the locket's alone, with `images`, if given,
/// as their disks, and each host's firewall rule admitting the ports its requirements name;
/// otherwise no project is read. The records its `[locket] modules` state and its hosts'
/// requirements derive records of the zones, each zone's client reading the records the locket
/// marks, and the Resend domains they send from,
/// each managed with the key a host names, opened with the host's seed
/// ([`provision::Declared::with_requirements`]); a domain only a previous system sent from is
/// managed with its key as that system holds it, and is not seen where that key does not open.
/// A locket that did not evaluate reads no zone.
///
/// # Errors
///
/// - [`Error::Io`] or [`Error::Ignore`] if the declaration cannot be read.
/// - [`Error::Declared`] if `accounts/` holds what its layout does not name.
/// - [`Error::Provision`] if an account breaks its provider's grammar, a cloud host names an
///   undeclared project, or a host's requirements conflict with a zone or another host's.
pub fn accounts<'a>(
    infrastructure: impl AsRef<Path>,
    root: &Seed<Root>,
    hosts: Hosts<'_>,
    images: Option<&'a dyn provision::Images>,
) -> Result<provision::Accounts<'a>> {
    let infrastructure = infrastructure.as_ref();
    let (directory, mut declaration) = declared_in(infrastructure)?;
    match hosts {
        Hosts::Evaluated {
            locket: declared,
            records,
            requirements,
            previous,
        } => {
            if let Some(gateway) = declared.gateway() {
                public(declared, gateway, requirements)?;
            }
            let chain = crate::manifest::lockets(infrastructure)?
                .into_keys()
                .filter(|name| name != declared.name())
                .map(|name| root.child(&name).id().to_z32())
                .collect();
            let owner = google_cloud::Locket {
                name: declared.name().to_string(),
                id: declared.id().to_z32(),
                chain,
            };
            let cloud_hosts = declared
                .hosts()
                .filter(|host| matches!(host.machine(), Machine::Cloud(_)))
                .map(|host| {
                    let required = requirements.get(host.name()).ok_or_else(|| {
                        Error::declared(format!(
                            "cloud host `{}` has no requirements evaluated",
                            host.name()
                        ))
                    })?;
                    let store = declared.bucket(host).is_some();
                    Ok(cloud(host, required.ports.iter().copied(), store))
                })
                .collect::<Result<Vec<_>>>()?;
            declaration = declaration
                .with_hosts(&owner, cloud_hosts.into_iter().flatten())?
                .with_requirements(
                    &owner,
                    records,
                    requirements,
                    &keys(root, declared, requirements, previous)?,
                )?;
        }
        Hosts::Unevaluated => declaration = declaration.unevaluated(),
        Hosts::Absent => {}
    }
    Ok(declaration.open(|provider| token(&directory, root, provider), images))
}

/// Reads the accounts `accounts/` declares in the declaration `infrastructure`, less what its
/// ignore files exclude, with the declaration's tree.
///
/// # Errors
///
/// - [`Error::Io`] or [`Error::Ignore`] if the declaration cannot be read.
/// - [`Error::Declared`] if `accounts/` holds what its layout does not name.
/// - [`Error::Provision`] if an account breaks its provider's grammar.
fn declared_in(infrastructure: &Path) -> Result<(FileSystemObject, provision::Declared)> {
    let directory = tree::directory(infrastructure)?;
    let dir = Path::new(ACCOUNTS);
    let refused = |path: &Path| {
        Error::declared(format!(
            "unexpected `{}`: expected `{ACCOUNTS}/<provider>/{TOKEN}` and \
             `{ACCOUNTS}/<provider>/<account>.toml`",
            path.display()
        ))
    };
    let mut accounts = Vec::new();
    if let Some(object) = tree::within(&directory, dir) {
        let FileSystemObject::Directory(providers) = object else {
            return Err(refused(dir));
        };
        for (provider, object) in providers {
            let path = dir.join(provider);
            let (Some(provider), FileSystemObject::Directory(entries)) =
                (provider.to_str(), object)
            else {
                return Err(refused(&path));
            };
            if provider.parse::<Provider>().is_err() {
                return Err(Error::declared(format!(
                    "unknown provider `{provider}` in `{ACCOUNTS}/`"
                )));
            }
            for (name, object) in entries {
                let path = path.join(name);
                let name = name.to_str().ok_or_else(|| refused(&path))?;
                match object {
                    FileSystemObject::Regular { .. } if name == TOKEN => {}
                    FileSystemObject::Regular { contents, .. } => {
                        let account = name
                            .strip_suffix(".toml")
                            .filter(|stem| !stem.is_empty())
                            .ok_or_else(|| refused(&path))?;
                        let text = std::str::from_utf8(contents).map_err(|_| refused(&path))?;
                        accounts.push(provision::Source {
                            provider,
                            account,
                            text,
                        });
                    }
                    FileSystemObject::Directory(_) => {
                        return Err(Error::declared(format!(
                            "unexpected directory `{}`: an account is one file, `{}.toml`",
                            path.display(),
                            path.display()
                        )));
                    }
                    FileSystemObject::Symlink { .. } => return Err(refused(&path)),
                }
            }
        }
    }
    let declaration = provision::Declared::new(accounts)?;
    Ok((directory, declaration))
}

/// Returns the refusal of `host` running in `project`, which `accounts/` does not declare.
pub(crate) fn unknown_project(project: &str, host: &Name) -> Error {
    Error::declared_with_help(
        format!("unknown project `{project}` of host `{host}`"),
        format!(
            "declare it as `{ACCOUNTS}/{}/{project}.toml`",
            Provider::GoogleCloud
        ),
    )
}

/// Returns the cost of each Google Cloud project `accounts/` declares in `infrastructure` that
/// a host of the locket in `file`, when given, runs in, or whose file names its billing export,
/// read with the provider's token opened under `root` ([`provision::Declared::cost`]), or why
/// it was not; `None` for a project whose file names no export.
///
/// # Errors
///
/// - [`Error::Io`], [`Error::Ignore`], [`Error::Declared`] or [`Error::Provision`] as
///   [`accounts`] reads `accounts/`, and as [`hosts`](crate::hosts) reads `file`.
/// - [`Error::Declared`] if a host runs in a project `accounts/` does not declare, or no
///   project is to be read.
pub async fn cost(
    infrastructure: impl AsRef<Path>,
    root: &Seed<Root>,
    file: Option<&Path>,
) -> Result<BTreeMap<String, Option<Result<google_cloud::Cost, provision::Failure>>>> {
    let (directory, declaration) = declared_in(infrastructure.as_ref())?;
    let hosts = match file {
        Some(file) => crate::hosts(file)?,
        None => BTreeMap::new(),
    };
    let declared = projects(&directory)?;
    let mut used = BTreeSet::new();
    for (name, host) in &hosts {
        if let Machine::Cloud(cloud) = &host.machine {
            let project = cloud.project();
            if !declared.contains_key(project) {
                return Err(unknown_project(project, name));
            }
            used.insert(project.to_owned());
        }
    }
    let costs = declaration
        .cost(&used, |provider| token(&directory, root, provider))
        .await;
    if costs.is_empty() {
        return Err(Error::declared_with_help(
            "no Google Cloud project to read",
            format!(
                "run a host in one, or name a project's billing export as \
                 `billing-export = \"<project>.<dataset>\"` in \
                 `{ACCOUNTS}/{}/<project>.toml`",
                Provider::GoogleCloud
            ),
        ));
    }
    Ok(costs)
}

/// Refuses, in `locket` with `gateway`, a name a host other than the gateway's answers to, and a
/// port another cloud host's firewall opens but its endpoint's: the gateway is the locket's
/// public edge.
///
/// # Errors
///
/// [`Error::Declared`] naming the host and the name or port, with the role's definition.
fn public(
    locket: &Locket,
    gateway: &Host,
    requirements: &BTreeMap<Name, Requirements>,
) -> Result<()> {
    let endpoint = Port::new(Protocol::Udp, protocol::Relay::PORT);
    let role = crate::Role::Gateway;
    let refused =
        |what: String| Error::declared_with_help(what, format!("`{role}` {}", role.definition()));
    for host in locket.hosts().filter(|host| host.name() != gateway.name()) {
        let Some(required) = requirements.get(host.name()) else {
            continue;
        };
        let name = host.name();
        if let Some(domain) = required.names.first() {
            let gateway = gateway.name();
            return Err(refused(format!(
                "name `{domain}` on host `{name}`, not the gateway `{gateway}`"
            )));
        }
        let cloud = matches!(host.machine(), Machine::Cloud(_));
        if let Some(port) = required
            .ports
            .iter()
            .find(|port| cloud && **port != endpoint)
        {
            return Err(refused(format!(
                "public port `{port}` on host `{name}`, not the gateway"
            )));
        }
    }
    Ok(())
}

/// Returns the keys of `locket`'s hosts with each host's seed under `root`: each Resend key a
/// host's `requirements` name, the sealed secret of one module it lists, opened; each domain a
/// host's `previous` system sent from whose key opens; the public key of each signing key a
/// host's DKIM record names; and the public key of each host's P-256 key of a bucket it states.
///
/// # Errors
///
/// [`Error::Declared`] when a key a host names is no secret it may read, or does not open as
/// text.
fn keys(
    root: &Seed<Root>,
    locket: &Locket,
    requirements: &BTreeMap<Name, Requirements>,
    previous: &Previous,
) -> Result<Keys> {
    let seed = |host: &Name| root.child(locket.name()).child(host);
    let opened = |host: &Name, secret: &RekeyedSecret| opened(root, locket, host, secret);
    let mut keys = Keys::default();
    for (host, required) in requirements {
        for (domain, sender) in &required.resend {
            let name = &sender.key;
            let secret = locket
                .host(host)?
                .secrets()
                .services
                .get(name)
                .ok_or_else(|| {
                    Error::declared_with_help(
                        format!(
                            "Resend key `{name}` of host `{host}` for `{domain}` not found in any \
                             module of the host"
                        ),
                        format!(
                            "seal it with `locket seal modules/<module>/<part>/secrets/{name}.secret`"
                        ),
                    )
                })?;
            let key = opened(host, secret).ok_or_else(|| {
                Error::declared(format!(
                    "Resend key `{name}` of host `{host}` does not open as text"
                ))
            })?;
            keys.named.insert((host.clone(), name.clone()), key);
        }
    }
    for (host, required) in requirements {
        let records = required.dns.values().flatten();
        for record in records {
            if let Content::Dkim(name) = &record.content {
                let public = seed(host).ed25519_key(name.as_str()).verifying_key();
                keys.dkim
                    .insert((host.clone(), name.clone()), public.to_bytes());
            }
        }
        for name in required.buckets.keys() {
            let public = *seed(host).p256_key(name.as_str()).verifying_key();
            keys.buckets.insert((host.clone(), name.clone()), public);
        }
    }
    for (host, domains) in previous {
        for (domain, secret) in domains {
            if let Some(key) = opened(host, secret) {
                keys.previous.insert(domain.clone(), key);
            }
        }
    }
    Ok(keys)
}

/// Returns the Resend key `secret`, rekeyed for `locket`'s host `host`, opened with the host's
/// seed under `root` as text; none when it does not open.
fn opened(root: &Seed<Root>, locket: &Locket, host: &Name, secret: &RekeyedSecret) -> Option<Key> {
    let seed = root.child(locket.name()).child(host);
    let text = String::from_utf8(secret.open(&seed).ok()?.to_vec()).ok()?;
    Some(Key(SecretString::from(text.trim().to_owned())))
}

/// Returns each Resend domain of `previous` whose key does not open for its host of `locket`
/// under `root`, by host: [`accounts`] does not see the domain, which stays at Resend.
#[must_use]
pub fn unopened(root: &Seed<Root>, locket: &Locket, previous: &Previous) -> Vec<(Name, Domain)> {
    previous
        .iter()
        .flat_map(|(host, domains)| domains.iter().map(move |domain| (host, domain)))
        .filter(|(host, (_, secret))| opened(root, locket, host, secret).is_none())
        .map(|(host, (domain, _))| (host.clone(), domain.clone()))
        .collect()
}

/// Returns `host` as its Google Cloud project's resources derive it, if it is a cloud host; its
/// firewall admits `ports`, those its system's firewall admits, and `store` says its project's
/// bucket backs its blob store.
fn cloud(
    host: &Host,
    ports: impl IntoIterator<Item = Port>,
    store: bool,
) -> Option<google_cloud::Host> {
    let Machine::Cloud(cloud) = host.machine() else {
        return None;
    };
    let architecture = match host.platform() {
        Platform::Aarch64Linux | Platform::Aarch64Darwin => Architecture::Arm64,
        Platform::X86_64Linux | Platform::X86_64Darwin => Architecture::X86_64,
    };
    Some(google_cloud::Host {
        name: host.name().to_string(),
        project: cloud.project().to_owned(),
        zone: cloud.zone().clone(),
        machine_type: cloud.machine_type().to_owned(),
        disk: cloud.disk(),
        architecture,
        ports: ports.into_iter().collect(),
        store,
        snapshots: cloud.snapshots(),
        restore: cloud.restore().cloned(),
    })
}

/// Opens `provider`'s token within `directory` under `root`.
fn token(
    directory: &FileSystemObject,
    root: &Seed<Root>,
    provider: Provider,
) -> Result<SecretString> {
    let secret = Secret::token(provider);
    let opened = secret.open(root, directory)?;
    let text = std::str::from_utf8(&opened)
        .map_err(|_| Error::declared(format!("invalid token `{secret}`: not UTF-8 text")))?;
    Ok(SecretString::from(text.to_owned()))
}
