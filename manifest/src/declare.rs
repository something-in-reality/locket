//! The declaration the files state, with what nix evaluated and what the key derives; what each
//! provider must hold; and the components the command's own kernel runs.

use std::collections::{BTreeMap, BTreeSet};

use identity::Credential;
use schema::declaration::{self, Declaration, Platform, Setting};
use schema::provider::dns::Kind;
use schema::provider::machine;
use schema::{Keep, Name, Topic, native, setting};

use crate::secrets::{self, Note};
use crate::{Class, Component, Error, Evaluated, Evaluation, Files, Locket, Place, Role, Stated};

/// What the key derives for a declaration: each host's credential, and each sealed file a host
/// reads ([`secrets`](crate::secrets())), sealed to that host, by the component that places it
/// and its setting, the bytes sealed to each host.
#[derive(Debug, Default)]
pub struct Keys {
    /// Each host's credential: the host's id is its seed's, and a provider stamps it into the
    /// machine it makes.
    pub credentials: BTreeMap<Name, Credential<identity::Host>>,
    /// Each sealed file a host reads, sealed to it.
    pub sealed: BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>,
}

/// What the declaration states, with the machines each vendor must hold and what a person reads
/// of the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The declaration.
    pub declaration: Declaration,
    /// The machines each vendor's provider must hold, by the vendor, then by the account.
    pub machines: BTreeMap<Name, BTreeMap<String, Vec<machine::Machine>>>,
    /// What a person reads of the files.
    pub notes: Vec<Note>,
}

/// An app's flake to evaluate: its address, and the platform it is built on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Its flake's address.
    pub address: String,
    /// The platform a builder builds it on.
    pub platform: Platform,
}

/// Returns the file name of the image of `platform` in the release's directory of images.
#[must_use]
pub fn image(platform: Platform) -> String {
    format!("{}.raw.zst", platform.as_str())
}

/// Returns each app of `locket` to evaluate, by name: its flake, built on the first platform, in
/// [`Platform`]'s order, of a builder.
///
/// # Errors
///
/// Returns [`Error::NoBuilder`] where the locket has apps and no builder.
pub fn apps(locket: &Locket) -> Result<BTreeMap<Name, Source>, Error> {
    let builders = platforms(locket);
    let mut apps = BTreeMap::new();
    for (name, app) in &locket.apps {
        let platform = *builders.first().ok_or(Error::NoBuilder)?;
        let source = Source {
            address: app.source.clone(),
            platform,
        };
        apps.insert(name.clone(), source);
    }
    Ok(apps)
}

/// Returns the platforms of `locket`'s builders.
fn platforms(locket: &Locket) -> BTreeSet<Platform> {
    let builders = locket.with(Role::Builder);
    builders.map(|name| locket.hosts[name].platform).collect()
}

/// Returns the components the command's own kernel runs, which no declaration states: each
/// component of `release` that lists `command`, and each that lists `account` where `files` state
/// an account of its name, its vendor, with the vendor's token of `tokens` as its setting
/// `token`, and the settings `given`, which the command gives.
///
/// # Errors
///
/// Returns the errors of [`Component::grants`].
pub fn command(
    files: &Files,
    release: &BTreeMap<Name, Stated>,
    tokens: &BTreeMap<Name, String>,
    given: &BTreeMap<String, String>,
) -> Result<BTreeMap<Name, declaration::Component>, Error> {
    let mut command = BTreeMap::new();
    for (name, stated) in release {
        if !commands(files, name, stated) {
            continue;
        }
        let mut values = stated.component.settings.clone();
        values.extend(given.clone());
        if let Some(token) = tokens.get(name) {
            values.insert(TOKEN.to_owned(), token.clone());
        }
        let grants = stated.component.grants(name, &values)?;
        let settings = values
            .into_iter()
            .map(|(setting, value)| (setting, Setting::Value(value)))
            .collect();
        let component = declaration::Component {
            source: declaration::Source::Release,
            world: stated.world.clone(),
            hosts: Vec::new(),
            names: Vec::new(),
            settings,
            grants,
            memory: stated.component.memory,
        };
        command.insert(name.clone(), component);
    }
    Ok(command)
}

/// Returns whether the component `name` of the release, stated as `stated`, runs in the
/// command's kernel: where it lists `command`, or `account` and `files` state an account of it.
fn commands(files: &Files, name: &Name, stated: &Stated) -> bool {
    let runs = &stated.component.runs;
    runs.contains(&Place::Command)
        || (runs.contains(&Place::Account) && files.accounts.contains_key(name))
}

/// Returns what `evaluated` states of each host of `locket`, by the host's name; a host it lacks
/// is absent.
pub(crate) fn evaluations<'a>(
    locket: &'a Locket,
    evaluated: &'a Evaluated,
) -> BTreeMap<&'a Name, &'a Evaluation> {
    let hosts = locket.hosts.keys();
    hosts
        .filter_map(|name| Some((name, evaluated.host(&locket.name, name)?)))
        .collect()
}

/// Returns the hostnames the modules of the host `evaluation` states serve, as the declaration
/// states them: each with ports, its public ports, and the port of the host each reaches.
fn network(evaluation: &Evaluation) -> BTreeMap<String, BTreeMap<u16, u16>> {
    let served = evaluation.served();
    served
        .map(|(name, ports)| (name.clone(), ports.clone()))
        .collect()
}

/// Returns the hosts of `locket` each component of `release` runs on, by its `runs`: each host
/// of a class or a role it lists, and, where it lists `hostnames`, each host whose modules serve
/// a hostname on a port, as `evaluations` states them.
pub(crate) fn placements(
    locket: &Locket,
    release: &BTreeMap<Name, Stated>,
    evaluations: &BTreeMap<&Name, &Evaluation>,
) -> BTreeMap<Name, Vec<Name>> {
    release
        .iter()
        .map(|(component, stated)| {
            let runs = &stated.component.runs;
            let hosts = locket.hosts.iter().filter(|(name, host)| {
                let networked = evaluations
                    .get(name)
                    .is_some_and(|evaluation| evaluation.served().next().is_some());
                runs.contains(&Place::Class(Class::from(host.platform)))
                    || host
                        .roles
                        .iter()
                        .any(|&role| runs.contains(&Place::Role(role)))
                    || (networked && runs.contains(&Place::Hostnames))
            });
            let hosts = hosts.map(|(name, _)| name.clone()).collect();
            (component.clone(), hosts)
        })
        .collect()
}

/// Returns the declaration the locket `locket` of `files` states, with `release`, what each
/// component of locket's release states, `evaluated`, what nix states of the hosts and the apps,
/// and `keys`; with the machines each vendor must hold, and the notes of the files. Its serial is
/// 0: the command gives it the one after the declaration running, which it learns from the hosts.
///
/// Each host is stated with its system as `evaluated` states it, a store path and the derivation
/// that makes it; one `evaluated` lacks runs its image, states no hostname, and reads no sealed
/// file. A component of the release runs on each host its `runs` places it on. An app runs where
/// `locket.toml` places it, from its build's output. Each native component runs on every host. A
/// hostname of a module's `locket.hostnames` with ports is its host's
/// [`network`](declaration::Host::network), which the edges serve.
///
/// # Errors
///
/// Returns [`Error::NoLogs`] where no host is of the role `log`, [`Error::Unbuildable`] for a
/// host whose platform has no builder, [`Error::Reserved`] for an app named as a component of
/// locket, [`Error::Runs`] for an app whose `component.toml` states `runs`, the errors of
/// [`networks`] for the hostnames served, [`Error::StatedTwice`] for a topic stated twice,
/// [`Error::Settled`] for a setting locket gives, [`Error::Unset`] and [`Error::Port`] for a
/// grant of a setting that holds nothing or no port, the errors of
/// [`secrets`](crate::secrets()), [`Error::Unkeyed`] for a host `keys` has no credential of,
/// [`Error::Unprovided`] for a machine whose vendor no component provides, and
/// [`Error::Problem`] for the first of the declaration's [`problems`](Declaration::problems).
pub fn declare(
    files: &Files,
    locket: &Locket,
    release: &BTreeMap<Name, Stated>,
    evaluated: &Evaluated,
    keys: &Keys,
) -> Result<Declared, Error> {
    let logs: Vec<Name> = locket.with(Role::Log).cloned().collect();
    if logs.is_empty() {
        return Err(Error::NoLogs);
    }
    let builders = platforms(locket);
    if let Some((name, _)) =
        (locket.hosts.iter()).find(|(_, host)| !builders.contains(&host.platform))
    {
        return Err(Error::Unbuildable(name.clone()));
    }
    let evaluations = evaluations(locket, evaluated);
    let (secrets, mut notes) = secrets::secrets(files, locket, release, evaluated)?;
    let mut sealed = secrets::settings(&secrets, &keys.sealed);
    networks(locket, &evaluations)?;
    let placements = placements(locket, release, &evaluations);
    let mut topics: BTreeMap<Topic, Keep> = schema::keep().into_iter().collect();
    let mut produce = |produced: &BTreeMap<Topic, Keep>| -> Result<(), Error> {
        for (topic, &keep) in produced {
            if topics.insert(topic.clone(), keep).is_some() {
                return Err(Error::StatedTwice(topic.clone()));
            }
        }
        Ok(())
    };
    let mut components = BTreeMap::new();
    for (name, stated) in release {
        let hosts = &placements[name];
        if hosts.is_empty() {
            continue;
        }
        produce(&stated.component.topics)?;
        let values = stated.component.settings.clone();
        let sealed = sealed.remove(name).unwrap_or_default();
        let source = declaration::Source::Release;
        let placed = placed(name, stated, source, hosts.clone(), values, sealed)?;
        components.insert(name.clone(), placed);
    }
    let natives: BTreeSet<Name> = native::components([])
        .into_iter()
        .map(|(name, ..)| name)
        .collect();
    for (name, app) in &locket.apps {
        if release.contains_key(name) || natives.contains(name) {
            return Err(Error::Reserved(name.clone()));
        }
        let Some(flake) = evaluated.apps.get(name) else {
            continue;
        };
        let component = match &flake.component {
            Some(text) => text.parse::<Component>()?,
            None => Component::unstated(),
        };
        if !component.runs.is_empty() {
            return Err(Error::Runs(name.clone()));
        }
        produce(&component.topics)?;
        let stated = Stated {
            world: flake.world.clone(),
            component,
        };
        let source = declaration::Source::Store(flake.built.clone());
        let values = stated.component.settings.clone();
        let mut placed = placed(
            name,
            &stated,
            source,
            app.hosts.clone(),
            values,
            BTreeMap::new(),
        )?;
        placed.names = app.hostnames.clone();
        components.insert(name.clone(), placed);
    }
    let every: Vec<Name> = locket.hosts.keys().cloned().collect();
    let containers: BTreeSet<Topic> = components
        .values()
        .flat_map(|component: &declaration::Component| component.grants.containers.keys().cloned())
        .collect();
    for (name, world, grants) in native::components(&containers) {
        let component = declaration::Component {
            source: declaration::Source::Native,
            world,
            hosts: every.clone(),
            names: Vec::new(),
            settings: BTreeMap::new(),
            grants,
            memory: 0,
        };
        components.insert(name, component);
    }
    let mut hosts = BTreeMap::new();
    let mut machines: BTreeMap<Name, BTreeMap<String, Vec<machine::Machine>>> = BTreeMap::new();
    for (name, host) in &locket.hosts {
        let credential = keys
            .credentials
            .get(name)
            .ok_or_else(|| Error::Unkeyed(name.clone()))?;
        let evaluation = evaluations.get(name);
        if let Some(made) = &host.machine {
            let vendor = &made.provider;
            let provided = release
                .get(vendor)
                .is_some_and(|stated| commands(files, vendor, stated))
                || placements
                    .get(vendor)
                    .is_some_and(|hosts| !hosts.is_empty());
            if !provided {
                return Err(Error::Unprovided {
                    host: name.clone(),
                    vendor: vendor.clone(),
                });
            }
            // The vendor's firewall admits what an edge's own firewall admits, and nothing to any
            // other host.
            let ports = match evaluation {
                Some(evaluation) if host.roles.contains(&Role::Edge) => evaluation.firewall.clone(),
                _ => machine::Ports {
                    tcp: Vec::new(),
                    udp: Vec::new(),
                },
            };
            let account = machines.entry(vendor.clone()).or_default();
            account
                .entry(made.account.clone())
                .or_default()
                .push(machine::Machine {
                    host: name.to_string(),
                    platform: host.platform.into(),
                    settings: made.settings.clone(),
                    image: image(host.platform),
                    credential: credential.to_bytes().to_vec(),
                    ports,
                });
        }
        let declared = declaration::Host {
            id: credential.seed().id(),
            platform: host.platform,
            system: evaluation.map(|evaluation| evaluation.built()),
            machine: host.machine.clone(),
            objects: None,
            network: evaluation
                .map(|evaluation| network(evaluation))
                .unwrap_or_default(),
        };
        hosts.insert(name.clone(), declared);
    }
    let declaration = Declaration {
        locket: locket.name.clone(),
        serial: 0,
        hosts,
        logs,
        objects: locket.with(Role::Object).cloned().collect(),
        builders: locket.with(Role::Builder).cloned().collect(),
        edges: locket.with(Role::Edge).cloned().collect(),
        components,
        topics,
    };
    if let Some(problem) = declaration.problems().into_iter().next() {
        return Err(Error::Problem(problem));
    }
    notes.sort();
    Ok(Declared {
        declaration,
        machines,
        notes,
    })
}

/// The setting of a provider that holds its vendor's token.
const TOKEN: &str = "token";

/// Returns the component `name`, stated as `stated`, run as `source`, on `hosts`, with the
/// settings `values` and the sealed settings `sealed`.
///
/// # Errors
///
/// Returns [`Error::Settled`] for a setting the kernel or the command gives, and the errors of
/// [`Component::grants`].
fn placed(
    name: &Name,
    stated: &Stated,
    source: declaration::Source,
    hosts: Vec<Name>,
    values: BTreeMap<String, String>,
    sealed: BTreeMap<String, BTreeMap<Name, Vec<u8>>>,
) -> Result<declaration::Component, Error> {
    let given = |setting: &&String| setting::is_kernels(setting) || setting::is_commands(setting);
    if let Some(setting) = values.keys().find(given) {
        return Err(Error::Settled {
            component: name.clone(),
            setting: setting.clone(),
        });
    }
    let grants = stated.component.grants(name, &values)?;
    let mut settings: BTreeMap<String, Setting> = values
        .into_iter()
        .map(|(setting, value)| (setting, Setting::Value(value)))
        .collect();
    settings.extend(
        sealed
            .into_iter()
            .map(|(setting, to)| (setting, Setting::Sealed(to))),
    );
    Ok(declaration::Component {
        source,
        world: stated.world.clone(),
        hosts,
        names: Vec::new(),
        settings,
        grants,
        memory: stated.component.memory,
    })
}

/// The port of HTTP, which the edge's redirect to HTTPS holds.
const HTTP: u16 = 80;

/// Checks the hostnames the locket's apps and its hosts' modules serve, as `evaluations` states
/// the hosts': each is served once, the edges serve them, and the records of each are not of
/// its address.
///
/// # Errors
///
/// Returns [`Error::ServedTwice`] for a hostname two apps, two hosts' modules, or an app and a
/// module serve; [`Error::Edgeless`] for a module's hostname served on a port, or the locket's
/// relay, where no host is an edge; [`Error::Redirected`] for a module's hostname served on port
/// 80, which the edge's redirect holds; and [`Error::Addressed`] for an `A` or `AAAA` record a
/// module states of a hostname something serves.
fn networks(locket: &Locket, evaluations: &BTreeMap<&Name, &Evaluation>) -> Result<(), Error> {
    let apps = locket.apps.values().flat_map(|app| app.hostnames.iter());
    let modules: Vec<(&String, &BTreeMap<u16, u16>)> = evaluations
        .values()
        .flat_map(|evaluation| evaluation.served())
        .collect();
    let mut served = BTreeSet::new();
    for name in apps.chain(modules.iter().map(|(name, _)| *name)) {
        if !served.insert(name.clone()) {
            return Err(Error::ServedTwice(name.clone()));
        }
    }
    let redirected = modules.iter().find(|(_, ports)| ports.contains_key(&HTTP));
    if let Some((name, _)) = redirected {
        return Err(Error::Redirected((*name).clone()));
    }
    if locket.with(Role::Edge).next().is_none() {
        let relay = locket.relay.as_ref().and_then(|relay| relay.host_str());
        let module = modules.first().map(|(name, _)| name.as_str());
        if let Some(name) = module.or(relay) {
            return Err(Error::Edgeless(name.to_owned()));
        }
    }
    let records = evaluations
        .values()
        .flat_map(|evaluation| evaluation.records());
    for record in records {
        if matches!(record.kind, Kind::A | Kind::Aaaa) && served.contains(&record.name) {
            return Err(Error::Addressed(record.name));
        }
    }
    Ok(())
}
