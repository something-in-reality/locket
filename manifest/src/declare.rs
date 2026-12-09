//! The declaration the files state, with what nix evaluated and what exists; and what each
//! provider must hold.

use std::collections::{BTreeMap, BTreeSet};

use identity::Credential;
use schema::blob::Object;
use schema::declaration::{self, Declaration, Platform, Setting, Source, World};
use schema::deploy::{Evaluate, Evaluated, Host as Evaluation, Source as AppSource};
use schema::nix::StorePath;
use schema::provider::dns::Kind;
use schema::provider::machine;
use schema::{Keep, Name, Topic, native, setting};

use crate::secrets::{self, Note};
use crate::{Class, Component, Error, Files, Locket, Place, Role, Stated};

/// What exists beside the files: what the command derives from the key, what is built, and what
/// the command gives the components of its own kernel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exists {
    /// One more than the declaration this replaces.
    pub serial: u64,
    /// Each host's credential, as its bytes: the host's id is its seed's, and a provider stamps
    /// it into the machine it makes.
    pub credentials: BTreeMap<Name, Vec<u8>>,
    /// The system each host runs, by its name; a host it lacks runs its image as it is.
    pub systems: BTreeMap<Name, StorePath>,
    /// The WebAssembly of each component that exists: each of the release, and each app built.
    pub sources: BTreeMap<Name, Object>,
    /// Each sealed file a host reads ([`secrets`](crate::secrets())), sealed to that host: by the
    /// component that places it and its setting, the bytes sealed to each host.
    pub sealed: BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>,
    /// The settings the command gives the components of its own kernel: the locket's directory,
    /// the release's images, and its cache's port.
    pub given: BTreeMap<String, String>,
    /// Each vendor's token, opened, which its provider reads in the command's kernel alone.
    pub tokens: BTreeMap<Name, String>,
}

/// What the files state, with what was evaluated and what exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The declaration.
    pub declaration: Declaration,
    /// The components the command's own kernel runs, which no declaration states: each of the
    /// release that runs in the command, and each vendor's provider where an account of it is
    /// stated.
    pub command: BTreeMap<Name, declaration::Component>,
    /// The machines each vendor's provider must hold, by the vendor.
    pub machines: BTreeMap<Name, Vec<machine::Machine>>,
    /// What a person reads of the files.
    pub notes: Vec<Note>,
}

/// Returns the file name of the image of `platform` in the release's directory of images.
#[must_use]
pub fn image(platform: Platform) -> String {
    format!("{}.raw.zst", platform.as_str())
}

/// Returns what `deploy` evaluates for the locket `locket` of `files`: the configuration of each
/// host of each locket `files` state, so a sealed file another locket of a chain reads is read,
/// and each app of `locket`, built on the first platform, in [`Platform`]'s order, of a builder.
///
/// # Errors
///
/// Returns [`Error::Unbuildable`] for a host of `locket` whose platform has no builder, and
/// [`Error::NoBuilder`] where the locket has apps and no builder.
pub fn evaluation(files: &Files, locket: &Locket) -> Result<Evaluate, Error> {
    let builders: BTreeSet<Platform> = locket
        .with(Role::Builder)
        .map(|name| locket.hosts[name].platform)
        .collect();
    if let Some((name, _)) = locket
        .hosts
        .iter()
        .find(|(_, host)| !builders.contains(&host.platform))
    {
        return Err(Error::Unbuildable(name.clone()));
    }
    let hosts = files
        .lockets
        .values()
        .flat_map(|stated| {
            let names = stated.hosts.keys();
            names.map(|name| files.configuration(&stated.name, name))
        })
        .collect();
    let mut apps = Vec::new();
    for (name, app) in &locket.apps {
        let platform = *builders.first().ok_or(Error::NoBuilder)?;
        let source = AppSource {
            address: app.source.clone(),
            platform: platform.into(),
        };
        apps.push((name.to_string(), source));
    }
    Ok(Evaluate { hosts, apps })
}

/// Returns what `evaluated` states of each host of the locket `locket` of `files`, by the host's
/// name; a host it lacks is absent.
pub(crate) fn evaluations<'a>(
    files: &Files,
    locket: &'a Locket,
    evaluated: &'a Evaluated,
) -> BTreeMap<&'a Name, &'a Evaluation> {
    locket
        .hosts
        .keys()
        .filter_map(|name| {
            let configuration = files.configuration(&locket.name, name);
            let (_, evaluation) = evaluated
                .hosts
                .iter()
                .find(|(evaluated, _)| *evaluated == configuration)?;
            Some((name, evaluation))
        })
        .collect()
}

/// Returns the names the modules of the host `evaluation` states serve, as the declaration
/// states them: each name with ports, its public ports, and the port of the host each reaches.
fn network(evaluation: &Evaluation) -> BTreeMap<String, BTreeMap<u16, u16>> {
    let served = evaluation.network.iter();
    served
        .filter(|network| !network.ports.is_empty())
        .map(|network| {
            let ports = network
                .ports
                .iter()
                .map(|forward| (forward.port, forward.to));
            (network.name.clone(), ports.collect())
        })
        .collect()
}

/// Returns the hosts of `locket` each component of `release` runs on, by its `runs`: each host
/// of a class or a role it lists, and, where it lists `network`, each host whose modules serve
/// a name on a port, as `evaluations` states them.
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
                    .is_some_and(|evaluation| !network(evaluation).is_empty());
                runs.contains(&Place::Class(Class::from(host.platform)))
                    || host
                        .roles
                        .iter()
                        .any(|&role| runs.contains(&Place::Role(role)))
                    || (networked && runs.contains(&Place::Network))
            });
            let hosts = hosts.map(|(name, _)| name.clone()).collect();
            (component.clone(), hosts)
        })
        .collect()
}

/// Returns the declaration the locket `locket` of `files` states, with `release`, what each
/// component of locket's release states, `evaluated`, what nix states of the hosts and the apps,
/// and `exists`; with the components the command's kernel runs, the machines each vendor must
/// hold, and the notes of the files.
///
/// A component of the release runs on each host its `runs` places it on, and in the command's
/// kernel where it lists `command`, or `account` and the files state an account of its name. An
/// app runs where `locket.toml` places it, once it is built. Each native component runs on every
/// host. A host is stated with the system `exists` names for it, or none; one `evaluated` lacks
/// states no name, and reads no sealed file. A name of a module's `locket.network` with ports is
/// its host's [`network`](declaration::Host::network), which the edges serve.
///
/// # Errors
///
/// Returns [`Error::NoStores`] where no host is a store host, [`Error::Reserved`] for an app
/// named as a component of locket, [`Error::Runs`] for an app whose `component.toml` states
/// `runs`, the errors of [`networks`] for the names served, [`Error::StatedTwice`] for a topic
/// stated twice, [`Error::Settled`] for a setting locket gives, [`Error::Unset`] and
/// [`Error::Port`] for a grant of a setting that holds nothing or no port, the errors of
/// [`secrets`](crate::secrets()), [`Error::Unkeyed`] for a host `exists` has no credential of,
/// [`Error::Unprovided`] for a machine whose vendor no component provides, and
/// [`Error::Problem`] for the first of the declaration's [`problems`](Declaration::problems).
pub fn declare(
    files: &Files,
    locket: &Locket,
    release: &BTreeMap<Name, Stated>,
    evaluated: &Evaluated,
    exists: &Exists,
) -> Result<Declared, Error> {
    let stores = locket.stores();
    if stores.is_empty() {
        return Err(Error::NoStores);
    }
    let evaluations = evaluations(files, locket, evaluated);
    let (secrets, mut notes) = secrets::secrets(files, locket, release, evaluated)?;
    let mut sealed = secrets::settings(&secrets, &exists.sealed);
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
    let mut command = BTreeMap::new();
    for (name, release) in release {
        let Some(&source) = exists.sources.get(name) else {
            continue;
        };
        let component = &release.component;
        let hosts = &placements[name];
        let commands = component.runs.contains(&Place::Command)
            || (component.runs.contains(&Place::Account) && files.accounts.contains_key(name));
        if hosts.is_empty() && !commands {
            continue;
        }
        produce(&component.topics)?;
        if !hosts.is_empty() {
            let values = component.settings.clone();
            let sealed = sealed.remove(name).unwrap_or_default();
            let placed = placed(name, release, source, hosts.clone(), values, sealed)?;
            components.insert(name.clone(), placed);
        }
        if commands {
            let mut values = component.settings.clone();
            values.extend(exists.given.clone());
            if let Some(accounts) = files.accounts.get(name) {
                values.extend(
                    accounts
                        .iter()
                        .map(|(account, text)| (format!("{account}.toml"), text.clone())),
                );
            }
            if let Some(token) = exists.tokens.get(name) {
                values.insert(TOKEN.to_owned(), token.clone());
            }
            let grants = component.grants(name, &values)?;
            let settings = values
                .into_iter()
                .map(|(setting, value)| (setting, Setting::Value(value)))
                .collect();
            let run = declaration::Component {
                source: Source::Blob(source),
                world: release.world.clone(),
                hosts: Vec::new(),
                names: Vec::new(),
                settings,
                grants,
                memory: component.memory,
            };
            command.insert(name.clone(), run);
        }
    }
    let natives: BTreeSet<Name> = native::components([])
        .into_iter()
        .map(|(name, ..)| name)
        .collect();
    for (name, app) in &locket.apps {
        if release.contains_key(name) || natives.contains(name) {
            return Err(Error::Reserved(name.clone()));
        }
        let Some((_, evaluation)) = evaluated.apps.iter().find(|(app, _)| app == name.as_str())
        else {
            continue;
        };
        let component = match &evaluation.requirements {
            Some(text) => text.parse::<Component>()?,
            None => Component::unstated(),
        };
        if !component.runs.is_empty() {
            return Err(Error::Runs(name.clone()));
        }
        produce(&component.topics)?;
        let Some(&source) = exists.sources.get(name) else {
            continue;
        };
        let world = World {
            imports: evaluation.imports.clone(),
            exports: evaluation.exports.clone(),
        };
        let stated = Stated { world, component };
        let mut placed = placed(
            name,
            &stated,
            source,
            app.hosts.clone(),
            stated.component.settings.clone(),
            BTreeMap::new(),
        )?;
        placed.names = app.names.clone();
        components.insert(name.clone(), placed);
    }
    let every: Vec<Name> = locket.hosts.keys().cloned().collect();
    let containers: BTreeSet<Topic> = components
        .values()
        .flat_map(|component: &declaration::Component| component.grants.containers.keys().cloned())
        .collect();
    for (name, world, grants) in native::components(&containers) {
        let component = declaration::Component {
            source: Source::Native,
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
    let mut machines: BTreeMap<Name, Vec<machine::Machine>> = BTreeMap::new();
    for (name, host) in &locket.hosts {
        let credential = exists.credentials.get(name).map(Vec::as_slice);
        let id = credential
            .and_then(|bytes| Credential::<identity::Host>::try_from(bytes).ok())
            .map(|credential| credential.seed().id())
            .ok_or_else(|| Error::Unkeyed(name.clone()))?;
        if let Some(made) = &host.machine {
            let vendor = &made.provider;
            let provided = command.contains_key(vendor)
                || placements
                    .get(vendor)
                    .is_some_and(|hosts| !hosts.is_empty());
            if !provided {
                return Err(Error::Unprovided {
                    host: name.clone(),
                    vendor: vendor.clone(),
                });
            }
            let ports = evaluations
                .get(name)
                .map(|evaluation| evaluation.firewall.clone())
                .unwrap_or(machine::Ports {
                    tcp: Vec::new(),
                    udp: Vec::new(),
                });
            machines
                .entry(vendor.clone())
                .or_default()
                .push(machine::Machine {
                    host: name.to_string(),
                    platform: host.platform.into(),
                    settings: made.settings.clone().into_iter().collect(),
                    image: image(host.platform),
                    credential: exists.credentials.get(name).cloned().unwrap_or_default(),
                    addresses: Vec::new(),
                    ports,
                });
        }
        let declared = declaration::Host {
            id,
            platform: host.platform,
            system: exists.systems.get(name).cloned(),
            machine: host.machine.clone(),
            network: evaluations
                .get(name)
                .map(|evaluation| network(evaluation))
                .unwrap_or_default(),
        };
        hosts.insert(name.clone(), declared);
    }
    let declaration = Declaration {
        locket: locket.name.clone(),
        serial: exists.serial,
        hosts,
        stores,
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
        command,
        machines,
        notes,
    })
}

/// The setting of a provider that holds its vendor's token.
const TOKEN: &str = "token";

/// Returns the component `name`, stated as `stated`, of the blob `source`, on `hosts`, with the
/// settings `values` and the sealed settings `sealed`.
///
/// # Errors
///
/// Returns [`Error::Settled`] for a setting the kernel or the command gives, and the errors of
/// [`Component::grants`].
fn placed(
    name: &Name,
    stated: &Stated,
    source: Object,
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
        source: Source::Blob(source),
        world: stated.world.clone(),
        hosts,
        names: Vec::new(),
        settings,
        grants,
        memory: stated.component.memory,
    })
}

/// Checks the names the locket's apps and its hosts' modules serve, as `evaluations` states
/// the hosts': each is served once, the edges serve them, and the records of each are not of
/// its address.
///
/// # Errors
///
/// Returns [`Error::ServedTwice`] for a name two apps, two hosts' modules, or an app and a
/// module serve; [`Error::Edgeless`] for a module's name served on a port, or the locket's
/// relay, where no host is an edge; [`Error::Redirected`] for a module's name served on port
/// 80, which the edge's redirect holds; and [`Error::Addressed`] for an `A` or `AAAA` record a
/// module states of a name something serves.
/// The port of HTTP, which the edge's redirect to HTTPS holds.
const HTTP: u16 = 80;

fn networks(locket: &Locket, evaluations: &BTreeMap<&Name, &Evaluation>) -> Result<(), Error> {
    let apps = locket.apps.values().flat_map(|app| app.names.iter());
    let modules: Vec<&String> = evaluations
        .values()
        .flat_map(|evaluation| {
            let served = evaluation.network.iter();
            served
                .filter(|network| !network.ports.is_empty())
                .map(|network| &network.name)
        })
        .collect();
    let mut served = BTreeSet::new();
    for name in apps.chain(modules.iter().copied()) {
        if !served.insert(name.clone()) {
            return Err(Error::ServedTwice(name.clone()));
        }
    }
    let redirected = evaluations
        .values()
        .flat_map(|evaluation| evaluation.network.iter())
        .find(|network| network.ports.iter().any(|forward| forward.port == HTTP));
    if let Some(network) = redirected {
        return Err(Error::Redirected(network.name.clone()));
    }
    if locket.with(Role::Edge).next().is_none() {
        let relay = locket.relay.as_ref().and_then(|relay| relay.host_str());
        if let Some(name) = modules.first().map(|name| name.as_str()).or(relay) {
            return Err(Error::Edgeless(name.to_owned()));
        }
    }
    let records = evaluations
        .values()
        .flat_map(|evaluation| evaluation.network.iter())
        .flat_map(|network| network.records.iter());
    for record in records {
        if matches!(record.kind, Kind::A | Kind::Aaaa) && served.contains(&record.name) {
            return Err(Error::Addressed(record.name.clone()));
        }
    }
    Ok(())
}
