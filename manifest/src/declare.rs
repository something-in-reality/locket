//! The declaration the files state, with what nix evaluated and what the key derives; what each
//! provider must hold; and the components the command's own kernel runs.

use std::collections::{BTreeMap, BTreeSet};

use identity::Credential;
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use schema::declaration::{self, Declaration, Platform, Setting};
use schema::interface::OPENER;
use schema::provider::dns::Kind;
use schema::provider::{bucket, machine};
use schema::{Hostname, Name, Retention, TopicName, native, setting};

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
    /// The buckets each vendor's provider must hold, by the vendor, then by the account.
    pub buckets: BTreeMap<Name, BTreeMap<String, Vec<bucket::Bucket>>>,
    /// What a person reads of the files.
    pub notes: Vec<Note>,
}

/// An app's flake to evaluate: its flake reference, and the platform it is built on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Its flake reference.
    pub reference: String,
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
            reference: app.source.clone(),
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
            hostnames: Vec::new(),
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
fn network(evaluation: &Evaluation) -> BTreeMap<Hostname, BTreeMap<u16, u16>> {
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
/// [`hostnames`](declaration::Host::hostnames), which the edges serve.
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
/// [`Error::Unprovided`] for a machine whose vendor no component provides, and the errors of
/// [`routed`].
pub(crate) fn declare(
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
    let mut topics: BTreeMap<TopicName, Retention> = schema::retention().into_iter().collect();
    let mut produce = |produced: &BTreeMap<TopicName, Retention>| -> Result<(), Error> {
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
        placed.hostnames = app.hostnames.clone();
        components.insert(name.clone(), placed);
    }
    for (name, component) in &mut components {
        hold(name, component, keys)?;
    }
    let every: Vec<Name> = locket.hosts.keys().cloned().collect();
    let containers: BTreeSet<TopicName> = components
        .values()
        .flat_map(|component: &declaration::Component| component.grants.containers.keys().cloned())
        .collect();
    for (name, world, grants) in native::components(&containers) {
        let component = declaration::Component {
            source: declaration::Source::Native,
            world,
            hosts: every.clone(),
            hostnames: Vec::new(),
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
            hostnames: evaluation
                .map(|evaluation| network(evaluation))
                .unwrap_or_default(),
        };
        hosts.insert(name.clone(), declared);
    }
    let buckets = buckets(
        files,
        locket,
        release,
        &placements,
        &evaluations,
        &components,
        keys,
    )?;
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
    routed(&declaration)?;
    notes.sort();
    Ok(Declared {
        declaration,
        machines,
        buckets,
        notes,
    })
}

/// Returns each bucket the hosts of `locket` write, by its vendor and its account: each of a
/// host's `locket.buckets`, which the component on it that places sealed files writes, and the
/// bucket a host of the role `object` keeps its objects in, which `object` writes. Each names its
/// writer, the JWK of the writer's P-256 key, and the issuer of its tokens, the locket's relay as
/// [`identity::issuer`] states it.
///
/// # Errors
///
/// Returns [`Error::Unprovided`] for a bucket whose vendor no component provides,
/// [`Error::Unopened`] for a host with buckets and no one component that places sealed files,
/// [`Error::BucketTwice`] for a bucket a host states twice, and [`Error::Unissued`] where a host
/// writes a bucket and the locket states no relay.
fn buckets(
    files: &Files,
    locket: &Locket,
    release: &BTreeMap<Name, Stated>,
    placements: &BTreeMap<Name, Vec<Name>>,
    evaluations: &BTreeMap<&Name, &Evaluation>,
    components: &BTreeMap<Name, declaration::Component>,
    keys: &Keys,
) -> Result<BTreeMap<Name, BTreeMap<String, Vec<bucket::Bucket>>>, Error> {
    let issuer = locket.relay.as_ref().map(identity::issuer);
    let mut buckets: BTreeMap<Name, BTreeMap<String, Vec<bucket::Bucket>>> = BTreeMap::new();
    for (name, host) in &locket.hosts {
        let stated = evaluations.get(name).map(|evaluation| &evaluation.buckets);
        let objects = host
            .objects
            .as_ref()
            .filter(|_| host.roles.contains(&Role::Object));
        if stated.is_none_or(BTreeMap::is_empty) && objects.is_none() {
            continue;
        }
        let issuer = issuer
            .clone()
            .ok_or_else(|| Error::Unissued(name.clone()))?;
        let credential = keys
            .credentials
            .get(name)
            .ok_or_else(|| Error::Unkeyed(name.clone()))?;
        let provided = |vendor: &Name| {
            let commanded = release
                .get(vendor)
                .is_some_and(|stated| commands(files, vendor, stated));
            let placed = placements
                .get(vendor)
                .is_some_and(|hosts| !hosts.is_empty());
            if commanded || placed {
                Ok(())
            } else {
                Err(Error::Unprovided {
                    host: name.clone(),
                    vendor: vendor.clone(),
                })
            }
        };
        let written = |writer: &Name, bucket: &str, directory: &str| {
            let placement = schema::Placement {
                component: writer.clone(),
                host: name.clone(),
            };
            let key = credential.seed().component(writer).p256_key();
            bucket::Bucket {
                host: name.to_string(),
                name: bucket.to_owned(),
                writer: schema::Principal::Component(placement).to_string(),
                key: identity::jwk(&key),
                issuer: issuer.clone(),
                directory: directory.to_owned(),
            }
        };
        let mut named = BTreeSet::new();
        if let Some(stated) = stated.filter(|stated| !stated.is_empty()) {
            let openers: Vec<&Name> = components
                .iter()
                .filter(|(_, component)| {
                    component.hosts.contains(name)
                        && component
                            .world
                            .exports
                            .iter()
                            .any(|export| export == OPENER)
                })
                .map(|(component, _)| component)
                .collect();
            let [opener] = openers[..] else {
                return Err(Error::Unopened(name.clone()));
            };
            for (bucket, stated) in stated {
                provided(&stated.vendor)?;
                named.insert(bucket.clone());
                let written = written(opener, bucket, &stated.directory);
                buckets
                    .entry(stated.vendor.clone())
                    .or_default()
                    .entry(stated.account.clone())
                    .or_default()
                    .push(written);
            }
        }
        if let Some(objects) = objects {
            provided(&objects.vendor)?;
            if !named.insert(objects.bucket.clone()) {
                return Err(Error::BucketTwice {
                    host: name.clone(),
                    bucket: objects.bucket.clone(),
                });
            }
            let writer = Name::from_static(native::OBJECT);
            buckets
                .entry(objects.vendor.clone())
                .or_default()
                .entry(objects.account.clone())
                .or_default()
                .push(written(&writer, &objects.bucket, ""));
        }
    }
    Ok(buckets)
}

/// The setting of the component that places sealed files that names the files of tokens it keeps
/// fresh: a line of each file's path and its audience.
const TOKENS: &str = "tokens";

/// Returns the declaration of `declared` with what its buckets' providers answered each bucket's
/// writer needs, `accessed`: the bucket of a host of the role `object` as the host's
/// [`objects`](declaration::Host::objects); each other as settings of the component that writes
/// it, sealed to its host by `keys`: `buckets/<name>/url`, `buckets/<name>/environment`, a line
/// `KEY=value` each, and each file the vendor names, with a line of [`TOKENS`] naming the
/// bucket's `token` and its audience, which that component's grant admits. An answer of no stated
/// bucket is passed over.
///
/// # Errors
///
/// Returns [`Error::Unkeyed`] for a host `keys` has no credential of.
pub fn accessed(
    declared: &Declared,
    keys: &Keys,
    accessed: &[bucket::BucketAccess],
) -> Result<Declaration, Error> {
    let mut declaration = declared.declaration.clone();
    let stated = declared
        .buckets
        .values()
        .flat_map(BTreeMap::values)
        .flatten();
    let mut tokens: BTreeMap<(Name, Name), Vec<String>> = BTreeMap::new();
    for access in accessed {
        let Some(bucket) = stated
            .clone()
            .find(|bucket| bucket.host == access.host && bucket.name == access.name)
        else {
            continue;
        };
        let Ok(host) = access.host.parse::<Name>() else {
            continue;
        };
        let Ok(schema::Principal::Component(writer)) = bucket.writer.parse() else {
            continue;
        };
        if writer.component.as_str() == native::OBJECT {
            if let Some(stated) = declaration.hosts.get_mut(&host) {
                stated.objects = Some(declaration::Objects {
                    url: access.url.clone(),
                    audience: access.audience.clone(),
                });
            }
            continue;
        }
        let credential = keys
            .credentials
            .get(&host)
            .ok_or_else(|| Error::Unkeyed(host.clone()))?;
        let Some(component) = declaration.components.get_mut(&writer.component) else {
            continue;
        };
        let directory = format!("buckets/{}", access.name);
        let environment: String = access
            .environment
            .iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect();
        let files = [
            ("url".to_owned(), access.url.clone()),
            ("environment".to_owned(), environment),
        ]
        .into_iter()
        .chain(access.files.iter().cloned());
        for (file, value) in files {
            let setting = format!("{directory}/{file}");
            let sealed = Setting::seal(credential.seed(), &writer.component, &setting, &value);
            seal(component, setting, host.clone(), sealed);
        }
        tokens
            .entry((writer.component.clone(), host))
            .or_default()
            .push(format!("{directory}/token {}", access.audience));
        if !component.grants.audiences.contains(&access.audience) {
            component.grants.audiences.push(access.audience.clone());
        }
    }
    for ((component, host), lines) in tokens {
        let credential = keys
            .credentials
            .get(&host)
            .ok_or_else(|| Error::Unkeyed(host.clone()))?;
        let value = lines.join("\n");
        let sealed = Setting::seal(credential.seed(), &component, TOKENS, &value);
        if let Some(component) = declaration.components.get_mut(&component) {
            seal(component, TOKENS.to_owned(), host, sealed);
        }
    }
    Ok(declaration)
}

/// Adds `sealed`, sealed to `host`, to the setting `setting` of `component`.
fn seal(component: &mut declaration::Component, setting: String, host: Name, sealed: Vec<u8>) {
    let entry = component
        .settings
        .entry(setting)
        .or_insert_with(|| Setting::Sealed(BTreeMap::new()));
    if let Setting::Sealed(hosts) = entry {
        hosts.insert(host, sealed);
    }
}

/// Seals to each host of the component `name`, `component`, each key its grant `keys` names, as
/// the setting of the key's name: the component's P-256 key of that name on the host, which
/// `locket:identity` signs with by the name, as PKCS #8 in PEM.
///
/// # Errors
///
/// Returns [`Error::Settled`] for a key named as a setting the component states, and
/// [`Error::Unkeyed`] for a host `keys` has no credential of.
fn hold(name: &Name, component: &mut declaration::Component, keys: &Keys) -> Result<(), Error> {
    for key in component.grants.keys.clone() {
        if component.settings.contains_key(&key) {
            return Err(Error::Settled {
                component: name.clone(),
                setting: key,
            });
        }
        for host in component.hosts.clone() {
            let credential = keys
                .credentials
                .get(&host)
                .ok_or_else(|| Error::Unkeyed(host.clone()))?;
            let held = credential.seed().component(name).named_p256_key(&key);
            let pem = held
                .to_pkcs8_pem(LineEnding::LF)
                .expect("a P-256 key encodes as PKCS #8");
            let sealed = Setting::seal(credential.seed(), name, &key, &pem);
            seal(component, key.clone(), host, sealed);
        }
    }
    Ok(())
}

/// The setting of a provider that holds its vendor's token.
const TOKEN: &str = "token";

/// Returns the component `name`, stated as `stated`, run as `source`, on `hosts`, with the
/// settings `values` and the sealed settings `sealed`.
///
/// # Errors
///
/// Returns [`Error::Settled`] for a setting the kernel gives, and the errors of
/// [`Component::grants`].
fn placed(
    name: &Name,
    stated: &Stated,
    source: declaration::Source,
    hosts: Vec<Name>,
    values: BTreeMap<String, String>,
    sealed: BTreeMap<String, BTreeMap<Name, Vec<u8>>>,
) -> Result<declaration::Component, Error> {
    if let Some(setting) = values.keys().find(|setting| setting::is_kernels(setting)) {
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
        hostnames: Vec::new(),
        settings,
        grants,
        memory: stated.component.memory,
    })
}

/// The port of HTTP, which the edge's redirect to HTTPS holds.
const HTTP: u16 = 80;

/// Checks the hostnames the locket's apps and its hosts' modules serve, as `evaluations` states
/// the hosts': each is served once, the edges serve them, and the records of each are not of
/// its reference.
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
    let modules: Vec<(&Hostname, &BTreeMap<u16, u16>)> = evaluations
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
        let relay = relay.and_then(|host| host.parse::<Hostname>().ok());
        let module = modules.first().map(|(name, _)| (*name).clone());
        if let Some(name) = module.or(relay) {
            return Err(Error::Edgeless(name));
        }
    }
    let records = evaluations
        .values()
        .flat_map(|evaluation| evaluation.records());
    for (name, record) in records {
        if matches!(record.kind, Kind::A | Kind::Aaaa) && served.contains(name) {
            return Err(Error::Addressed(name.clone()));
        }
    }
    Ok(())
}

/// Returns whether each component of `declaration` is placed, routed and granted as the kernel
/// can apply it. A WebAssembly component's import of a package's interface is routed to the one
/// component that exports it; the kernel serves every other `wasi:` interface, and a native
/// component may have no exporter to send to.
///
/// # Errors
///
/// [`Error::UnknownHost`] for a component on a host the declaration does not state,
/// [`Error::Unrouted`] for an import no one component exports, [`Error::UnknownTopic`] for a
/// grant of a topic the declaration does not state, and [`Error::Unhandled`] for a grant to
/// watch a topic whose handler the component does not export.
fn routed(declaration: &Declaration) -> Result<(), Error> {
    for (name, component) in &declaration.components {
        if let Some(host) =
            (component.hosts.iter()).find(|host| !declaration.hosts.contains_key(*host))
        {
            return Err(Error::UnknownHost {
                component: name.clone(),
                host: host.clone(),
            });
        }
        let routed = |interface: &&String| {
            interface.starts_with("wasi:") || declaration.route(name.as_str(), interface).is_some()
        };
        if component.source != declaration::Source::Native
            && let Some(interface) = component.world.imports.iter().find(|i| !routed(i))
        {
            return Err(Error::Unrouted {
                component: name.clone(),
                interface: interface.clone(),
            });
        }
        let grants = &component.grants;
        let granted = grants.topics.keys().chain(grants.containers.keys());
        if let Some(topic) = granted
            .into_iter()
            .find(|topic| !declaration.topics.contains_key(*topic))
        {
            return Err(Error::UnknownTopic {
                component: name.clone(),
                topic: topic.clone(),
            });
        }
        for (topic, uses) in &grants.topics {
            let unexported = |how: &&declaration::Use| {
                how.handler().is_some_and(|handler| {
                    !component
                        .world
                        .exports
                        .iter()
                        .any(|export| export == handler)
                })
            };
            if let Some(&how) = uses.iter().find(unexported) {
                return Err(Error::Unhandled {
                    component: name.clone(),
                    topic: topic.clone(),
                    how,
                });
            }
        }
    }
    Ok(())
}
