//! The declaration computed from the files, nix's evaluation and the keys derived from the root
//! key; the resources each provider must provide; and the components the operator's kernel runs.

use std::collections::{BTreeMap, BTreeSet};

use identity::Credential;
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use schema::declaration::{self, Declaration, Platform, Setting};
use schema::interface::OPENER;
use schema::provider::dns::Kind;
use schema::provider::{bucket, machine};
use schema::{Hostname, Name, Retention, TopicName, native, setting};

use crate::secrets::{self, Note};
use crate::{
    Account, Class, Component, Error, Evaluated, Evaluation, Files, Locket, Place, Role, Stated,
};

/// The keys derived from the root key for a declaration: each host's credential, and each sealed
/// file a host reads ([`secrets`](crate::secrets())), sealed to that host. The sealed files are
/// keyed by the component that places them and its setting, and contain the bytes sealed to each
/// host.
#[derive(Debug, Default)]
pub struct Keys {
    /// Each host's credential. The host's id is derived from its seed, and a provider writes the
    /// credential into the machine it creates.
    pub credentials: BTreeMap<Name, Credential<identity::Host>>,
    /// Each sealed file a host reads, sealed to that host.
    pub sealed: BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>,
}

/// The declaration without the buckets' access, with the machines and buckets each vendor must
/// provide and the notes about the files for a person to read.
/// [`declaration`](Declared::declaration) completes it with the access the buckets' providers
/// return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The declaration, without the buckets' access.
    declaration: Declaration,
    /// The machines each account's provider must provide.
    pub machines: BTreeMap<Account, Vec<machine::Machine>>,
    /// The buckets each account's provider must provide.
    pub buckets: BTreeMap<Account, Vec<bucket::Bucket>>,
    /// The notes about the files for a person to read.
    pub notes: Vec<Note>,
}

/// An app's flake to evaluate: its flake reference, and the platform it is built on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The flake reference.
    pub reference: String,
    /// The platform on which a builder builds the app.
    pub platform: Platform,
}

/// Returns each app of `locket` to evaluate, keyed by name. Each app's flake is built on the
/// first platform of a builder, in [`Platform`]'s order.
///
/// # Errors
///
/// Returns [`Error::NoBuilder`] if the locket has apps but no builder.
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

/// Returns the components that the operator's kernel runs, which no declaration contains. These
/// are each component of `release` that lists `command`, and each that lists `account` if
/// `files` contain an account of the vendor it is named after. A component receives its vendor's
/// token from `tokens` as its setting `token`.
///
/// # Errors
///
/// Returns the errors of [`Component::grants`].
pub fn command(
    files: &Files,
    release: &BTreeMap<Name, Stated>,
    tokens: &BTreeMap<Name, String>,
) -> Result<BTreeMap<Name, declaration::Component>, Error> {
    let mut command = BTreeMap::new();
    for (name, stated) in release {
        if !commands(files, name, stated) {
            continue;
        }
        let mut values = stated.component.settings.clone();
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

/// Returns whether the component `name` of the release, declared as `stated`, runs in the
/// operator's kernel. It does if it lists `command`, or if it lists `account` and `files`
/// contain an account for it.
fn commands(files: &Files, name: &Name, stated: &Stated) -> bool {
    let runs = &stated.component.runs;
    runs.contains(&Place::Command)
        || (runs.contains(&Place::Account)
            && files.accounts.iter().any(|account| account.vendor == *name))
}

/// Returns the evaluation in `evaluated` of each host of `locket`, keyed by the host's name. A
/// host missing from `evaluated` is omitted.
pub(crate) fn evaluations<'a>(
    locket: &'a Locket,
    evaluated: &'a Evaluated,
) -> BTreeMap<&'a Name, &'a Evaluation> {
    let hosts = locket.hosts.keys();
    hosts
        .filter_map(|name| Some((name, evaluated.host(&locket.name, name)?)))
        .collect()
}

/// Returns the hostnames served by the modules of the host described by `evaluation`, in the
/// form the declaration uses: each hostname with ports, mapping each public port to the port of
/// the host it reaches.
fn network(evaluation: &Evaluation) -> BTreeMap<Hostname, BTreeMap<u16, u16>> {
    let served = evaluation.served();
    served
        .map(|(name, ports)| (name.clone(), ports.clone()))
        .collect()
}

/// Returns the hosts of `locket` that each component of `release` runs on, according to its
/// `runs`: each host of a class or a role it lists and, if it lists `hostnames`, each host whose
/// modules serve a hostname on a port according to `evaluations`.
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

/// Returns the declaration of the locket `locket` of `files`, computed with `release` (the
/// settings of each component of locket's release), `evaluated` (nix's output for the hosts and
/// the apps) and `keys`. Also returns the machines each vendor must provide and the notes about
/// the files. The declaration's serial is 0; the command replaces it with the serial after the
/// running declaration's, which it learns from the hosts.
///
/// Each host is declared with its system from `evaluated`, as a store path and the derivation
/// that builds it. A host missing from `evaluated` runs its image, serves no hostname, and reads
/// no sealed file. A component of the release runs on each host that its `runs` places it on. An
/// app runs from its build's output where `locket.toml` places it. Each native component runs on
/// every host. A hostname with ports in a module's `locket.hostnames` is one of its host's
/// [`hostnames`](declaration::Host::hostnames), which the edges serve.
///
/// # Errors
///
/// Returns [`Error::NoLogs`] if no host has the role `log`, [`Error::Unbuildable`] for a host
/// whose platform has no builder, [`Error::Reserved`] for an app with the name of a component of
/// locket, [`Error::Runs`] for an app whose `component.toml` sets `runs`, the errors of
/// [`networks`] for the served hostnames, [`Error::StatedTwice`] for a topic declared twice,
/// [`Error::Settled`] for a setting that locket provides, [`Error::Unset`] and [`Error::Port`]
/// for a grant of a setting that has no value or no port, the errors of
/// [`secrets`](crate::secrets()), [`Error::Unkeyed`] for a host with no credential in `keys`,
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
    let mut machines: BTreeMap<Account, Vec<machine::Machine>> = BTreeMap::new();
    for (name, host) in &locket.hosts {
        let credential = keys
            .credentials
            .get(name)
            .ok_or_else(|| Error::Unkeyed(name.clone()))?;
        let evaluation = evaluations.get(name);
        let mut configured = None;
        if let Some(made) = &host.machine {
            let vendor = &made.vendor;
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
            // For an edge, the vendor's firewall admits the same ports as the edge's own firewall.
            // For any other host, it admits nothing.
            let ports = match evaluation {
                Some(evaluation) if host.roles.contains(&Role::Edge) => evaluation.firewall.clone(),
                _ => machine::Ports {
                    tcp: Vec::new(),
                    udp: Vec::new(),
                },
            };
            let account = locket.account(&files.accounts, name, made)?;
            let settings = toml::Value::try_from(&made.settings)
                .expect("a machine's settings are TOML's values")
                .to_string();
            machines
                .entry(account.clone())
                .or_default()
                .push(machine::Machine {
                    host: name.to_string(),
                    platform: host.platform.into(),
                    settings: settings.clone(),
                    credential: credential.to_bytes().to_vec(),
                    ports,
                });
            configured = Some(declaration::Machine {
                provider: vendor.clone(),
                account: account.name,
                settings,
            });
        }
        let declared = declaration::Host {
            id: credential.seed().id(),
            platform: host.platform,
            system: evaluation.map(|evaluation| evaluation.built()),
            machine: configured,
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

/// Returns each bucket that the hosts of `locket` write, keyed by its vendor and its account.
/// These are each bucket in a host's `locket.buckets`, written by the component on the host that
/// places sealed files, and the bucket in which a host with the role `object` stores its objects,
/// written by `object`. Each bucket names its writer, the JWK of the writer's P-256 key, and the
/// issuer of its tokens, which is the locket's relay as computed by [`identity::issuer`].
///
/// # Errors
///
/// Returns [`Error::Unprovided`] for a bucket whose vendor no component provides,
/// [`Error::Unopened`] for a host that has buckets but not exactly one component that places
/// sealed files, [`Error::BucketTwice`] for a bucket a host configures twice, and
/// [`Error::Unissued`] if a host writes to a bucket and the locket declares no relay.
fn buckets(
    files: &Files,
    locket: &Locket,
    release: &BTreeMap<Name, Stated>,
    placements: &BTreeMap<Name, Vec<Name>>,
    evaluations: &BTreeMap<&Name, &Evaluation>,
    components: &BTreeMap<Name, declaration::Component>,
    keys: &Keys,
) -> Result<BTreeMap<Account, Vec<bucket::Bucket>>, Error> {
    let issuer = locket.relay.as_ref().map(identity::issuer);
    let mut buckets: BTreeMap<Account, Vec<bucket::Bucket>> = BTreeMap::new();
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
        let provided = |vendor: &Name, account: &str| {
            let commanded = release
                .get(vendor)
                .is_some_and(|stated| commands(files, vendor, stated));
            let placed = placements
                .get(vendor)
                .is_some_and(|hosts| !hosts.is_empty());
            if !commanded && !placed {
                return Err(Error::Unprovided {
                    host: name.clone(),
                    vendor: vendor.clone(),
                });
            }
            let filed = files.account(vendor, account).cloned();
            filed.ok_or_else(|| Error::Unaccounted {
                host: name.clone(),
                vendor: vendor.clone(),
                account: account.to_owned(),
            })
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
                let account = provided(&stated.vendor, &stated.account)?;
                named.insert(bucket.clone());
                let written = written(opener, bucket, &stated.directory);
                buckets.entry(account).or_default().push(written);
            }
        }
        if let Some(objects) = objects {
            let account = provided(&objects.vendor, &objects.account)?;
            if !named.insert(objects.bucket.clone()) {
                return Err(Error::BucketTwice {
                    host: name.clone(),
                    bucket: objects.bucket.clone(),
                });
            }
            let writer = Name::from_static(native::OBJECT);
            buckets
                .entry(account)
                .or_default()
                .push(written(&writer, &objects.bucket, ""));
        }
    }
    Ok(buckets)
}

/// The setting of the component that places sealed files that lists the token files it keeps
/// fresh, with one line per file giving its path and its audience.
const TOKENS: &str = "tokens";

impl Declared {
    /// Returns the names of the declaration's hosts.
    pub fn hosts(&self) -> impl Iterator<Item = &Name> {
        self.declaration.hosts.keys()
    }

    /// Returns the declaration with `accessed`, the access that the buckets' providers returned
    /// for each bucket's writer. The bucket of a host with the role `object` becomes the host's
    /// [`objects`](declaration::Host::objects). Every other bucket becomes settings of the
    /// component that writes it, sealed to its host with `keys`: `buckets/<name>/url`,
    /// `buckets/<name>/environment` with one `KEY=value` line per variable, and each file the
    /// vendor names. A line in [`TOKENS`] names the bucket's `token` and its audience, and the
    /// component's grant admits that audience.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnknownBucket`] for an access to a bucket that is not declared, and
    /// [`Error::Unkeyed`] for a host with no credential in `keys`.
    pub fn declaration(
        &self,
        keys: &Keys,
        accessed: &[bucket::BucketAccess],
    ) -> Result<Declaration, Error> {
        let mut declaration = self.declaration.clone();
        let stated = self.buckets.values().flatten();
        let mut tokens: BTreeMap<(Name, Name), Vec<String>> = BTreeMap::new();
        for access in accessed {
            let bucket = (stated.clone())
                .find(|bucket| bucket.host == access.host && bucket.name == access.name)
                .ok_or_else(|| Error::UnknownBucket {
                    host: access.host.clone(),
                    bucket: access.name.clone(),
                })?;
            let host: Name = (bucket.host.parse()).expect("a declared bucket's host is a host");
            let writer = match bucket.writer.parse() {
                Ok(schema::Principal::Component(writer)) => writer.component,
                _ => unreachable!("a declared bucket's writer is a component"),
            };
            if writer.as_str() == native::OBJECT {
                let stated = (declaration.hosts.get_mut(&host)).expect("a declared host");
                stated.objects = Some(declaration::Objects {
                    url: access.url.clone(),
                    audience: access.audience.clone(),
                });
                continue;
            }
            let credential = keys
                .credentials
                .get(&host)
                .ok_or_else(|| Error::Unkeyed(host.clone()))?;
            let component = (declaration.components.get_mut(&writer))
                .expect("a declared bucket's writer is a declared component");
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
                let sealed = Setting::seal(credential.seed(), &writer, &setting, &value);
                seal(component, setting, host.clone(), sealed);
            }
            tokens
                .entry((writer.clone(), host))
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
            let component = (declaration.components.get_mut(&component))
                .expect("a declared bucket's writer is a declared component");
            seal(component, TOKENS.to_owned(), host, sealed);
        }
        Ok(declaration)
    }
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

/// Seals each key named by the `keys` grant of the component `name` (`component`) to each of
/// its hosts, as the setting with the key's name. The value is the component's P-256 key with
/// that name on the host, which `locket:identity` signs with under that name, encoded as PKCS #8
/// in PEM.
///
/// # Errors
///
/// Returns [`Error::Settled`] for a key with the name of a setting the component already sets,
/// and [`Error::Unkeyed`] for a host with no credential in `keys`.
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

/// The setting of a provider that contains its vendor's token.
const TOKEN: &str = "token";

/// Returns the component `name`, declared as `stated`, run from `source` on `hosts`, with the
/// settings `values` and the sealed settings `sealed`.
///
/// # Errors
///
/// Returns [`Error::Settled`] for a setting that the kernel provides, and the errors of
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

/// The HTTP port, which the edge uses for its redirect to HTTPS.
const HTTP: u16 = 80;

/// Checks the hostnames that the locket's apps and its hosts' modules serve, with the hosts as
/// `evaluations` describes them. Each hostname must be served once, the edges must serve them,
/// and no module may declare an address record for a served hostname.
///
/// # Errors
///
/// Returns [`Error::ServedTwice`] for a hostname served by two apps, two hosts' modules, or an
/// app and a module; [`Error::Edgeless`] for a module's hostname served on a port, or the
/// locket's relay, if no host is an edge; [`Error::Redirected`] for a module's hostname served on
/// port 80, which the edge uses for its redirect; and [`Error::Addressed`] for an `A` or `AAAA`
/// record that a module declares for a served hostname.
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

/// Checks that each component of `declaration` is placed, routed and granted in a way the kernel
/// can apply. A WebAssembly component's import of a package's interface is routed to the single
/// component that exports it. The kernel serves every other `wasi:` interface, and a native
/// component may have no exporter to send to.
///
/// # Errors
///
/// [`Error::UnknownHost`] for a component on a host that the declaration does not contain,
/// [`Error::Unrouted`] for an import that is not exported by exactly one component,
/// [`Error::UnknownTopic`] for a grant of a topic that the declaration does not contain, and
/// [`Error::Unhandled`] for a grant to watch a topic whose handler the component does not export.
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
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use expect_test::expect;
    use p256::pkcs8::DecodePrivateKey as _;
    use schema::declaration::{self, Mode, Platform, Setting, World};
    use schema::kernel::Status;
    use schema::provider::bucket::BucketAccess;
    use schema::provider::dns::Kind;
    use schema::provider::machine::Ports;
    use schema::{Event as _, Hostname, Name, Retention, TopicName, native};

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn the_fixture_declares_its_expected_declaration() {
        expect![[r#"
            Ok(
                Declared {
                    declaration: Declaration {
                        locket: Name(
                            "fixture",
                        ),
                        serial: 0,
                        hosts: {
                            Name(
                                "arm",
                            ): Host {
                                id: Id<Host>(94c08a8c130bafe26de12e038e738cfb21a4198b875cc3a67477ad52be90dc01),
                                platform: Aarch64Linux,
                                system: Some(
                                    Built {
                                        path: StorePath(
                                            "/nix/store/06s0li1kzfza8gsvnxl8dzzlp9q64d3w-system-arm",
                                        ),
                                        derivation: Derivation {
                                            path: StorePath(
                                                "/nix/store/1f3i8wrbnb3wyvdcl3h3vgc5csybwkij-system-arm.drv",
                                            ),
                                            platform: Aarch64Linux,
                                        },
                                    },
                                ),
                                machine: None,
                                objects: None,
                                hostnames: {
                                    Hostname(
                                        "site.example.org",
                                    ): {
                                        8443: 3000,
                                    },
                                },
                            },
                            Name(
                                "exeter",
                            ): Host {
                                id: Id<Host>(536b48740f6559a7a2c1b1cdf9dbfe04c8286d97e570c686f16b0b2c953fa752),
                                platform: X86_64Linux,
                                system: Some(
                                    Built {
                                        path: StorePath(
                                            "/nix/store/0nyysf41yn7mk30f0hfd6kqm0r5ag6k4-system-exeter",
                                        ),
                                        derivation: Derivation {
                                            path: StorePath(
                                                "/nix/store/0ds94fqary02nccndh7wf4h7nb50afws-system-exeter.drv",
                                            ),
                                            platform: X86_64Linux,
                                        },
                                    },
                                ),
                                machine: None,
                                objects: None,
                                hostnames: {
                                    Hostname(
                                        "mail.example.org",
                                    ): {
                                        25: 10025,
                                        443: 10443,
                                    },
                                },
                            },
                            Name(
                                "mac",
                            ): Host {
                                id: Id<Host>(4dbcb91ccdb16a909ef2e8410eca15292056c1110cecdeec7e2bd50fe8cfb058),
                                platform: Aarch64Darwin,
                                system: Some(
                                    Built {
                                        path: StorePath(
                                            "/nix/store/1ic134q3gdvdrcjw5z027fa322mfpbdz-system-mac",
                                        ),
                                        derivation: Derivation {
                                            path: StorePath(
                                                "/nix/store/1ckb4y43h7b5n6i701ammp7w8n1w17mn-system-mac.drv",
                                            ),
                                            platform: Aarch64Darwin,
                                        },
                                    },
                                ),
                                machine: None,
                                objects: None,
                                hostnames: {},
                            },
                        },
                        logs: [
                            Name(
                                "exeter",
                            ),
                        ],
                        objects: [
                            Name(
                                "exeter",
                            ),
                        ],
                        builders: [
                            Name(
                                "arm",
                            ),
                            Name(
                                "exeter",
                            ),
                            Name(
                                "mac",
                            ),
                        ],
                        edges: [
                            Name(
                                "exeter",
                            ),
                        ],
                        components: {
                            Name(
                                "hypervisor",
                            ): Component {
                                source: Release,
                                world: World {
                                    imports: [
                                        "wasi:config/store@0.2.0-rc.1",
                                        "wasi:clocks/system-clock@0.3.2",
                                        "wasi:filesystem/types@0.3.2",
                                        "wasi:filesystem/preopens@0.3.2",
                                    ],
                                    exports: [
                                        "locket:machine/provider@1.0.0",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {
                                    "guests": Value(
                                        "/Library/Application Support/locket/guests",
                                    ),
                                },
                                grants: Grants {
                                    filesystem: {
                                        "/Library/Application Support/locket/guests": Write,
                                    },
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [],
                                    keys: [],
                                    audiences: [],
                                    topics: {},
                                    containers: {},
                                },
                                memory: 536870912,
                            },
                            Name(
                                "kernel",
                            ): Component {
                                source: Native,
                                world: World {
                                    imports: [
                                        "locket:log/log@1.0.0",
                                        "locket:kernel/kernel@2.0.0",
                                    ],
                                    exports: [
                                        "locket:kernel/kernel@2.0.0",
                                        "locket:identity/identity@1.0.0",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {},
                                grants: Grants {
                                    filesystem: {},
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [],
                                    keys: [],
                                    audiences: [],
                                    topics: {
                                        TopicName(
                                            "locket:declaration@3",
                                        ): Read,
                                        TopicName(
                                            "locket:diagnostic@3",
                                        ): Write,
                                        TopicName(
                                            "locket:status@4",
                                        ): Write,
                                    },
                                    containers: {},
                                },
                                memory: 0,
                            },
                            Name(
                                "log",
                            ): Component {
                                source: Native,
                                world: World {
                                    imports: [],
                                    exports: [
                                        "locket:log/log@1.0.0",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {},
                                grants: Grants {
                                    filesystem: {},
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [],
                                    keys: [],
                                    audiences: [],
                                    topics: {},
                                    containers: {},
                                },
                                memory: 0,
                            },
                            Name(
                                "nix",
                            ): Component {
                                source: Release,
                                world: World {
                                    imports: [
                                        "wasi:clocks/system-clock@0.3.2",
                                        "wasi:filesystem/types@0.3.2",
                                        "wasi:filesystem/preopens@0.3.2",
                                        "wasi:config/store@0.2.0-rc.1",
                                        "locket:log/log@1.0.0",
                                        "locket:proc/proc@1.0.0",
                                    ],
                                    exports: [
                                        "wasi:cli/run@0.3.2",
                                        "locket:nix/store@2.0.0",
                                        "locket:nix/copy@2.0.0",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {},
                                grants: Grants {
                                    filesystem: {
                                        "/nix/var/nix/gcroots": Write,
                                    },
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [
                                        "nix",
                                        "nix-store",
                                    ],
                                    keys: [],
                                    audiences: [],
                                    topics: {
                                        TopicName(
                                            "locket:build@2",
                                        ): Write,
                                        TopicName(
                                            "locket:declaration@3",
                                        ): Read,
                                    },
                                    containers: {},
                                },
                                memory: 67108864,
                            },
                            Name(
                                "nix-darwin",
                            ): Component {
                                source: Release,
                                world: World {
                                    imports: [
                                        "wasi:clocks/system-clock@0.3.2",
                                        "wasi:filesystem/types@0.3.2",
                                        "wasi:filesystem/preopens@0.3.2",
                                        "wasi:config/store@0.2.0-rc.1",
                                        "locket:log/log@1.0.0",
                                        "locket:proc/proc@1.0.0",
                                        "locket:nix/store@2.0.0",
                                    ],
                                    exports: [
                                        "wasi:cli/run@0.3.2",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {},
                                grants: Grants {
                                    filesystem: {
                                        "/nix/var/nix/gcroots": Write,
                                        "/var/log/locket": Read,
                                    },
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [
                                        "nix",
                                        "nix-store",
                                        "nix-env",
                                        "readlink",
                                        "launchctl",
                                    ],
                                    keys: [],
                                    audiences: [],
                                    topics: {
                                        TopicName(
                                            "locket:declaration@3",
                                        ): Read,
                                        TopicName(
                                            "locket:switch@3",
                                        ): Write,
                                    },
                                    containers: {},
                                },
                                memory: 67108864,
                            },
                            Name(
                                "nixos",
                            ): Component {
                                source: Release,
                                world: World {
                                    imports: [
                                        "wasi:clocks/system-clock@0.3.2",
                                        "wasi:filesystem/types@0.3.2",
                                        "wasi:filesystem/preopens@0.3.2",
                                        "wasi:config/store@0.2.0-rc.1",
                                        "locket:log/log@1.0.0",
                                        "locket:proc/proc@1.0.0",
                                        "locket:nix/store@2.0.0",
                                    ],
                                    exports: [
                                        "wasi:cli/run@0.3.2",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                ],
                                hostnames: [],
                                settings: {
                                    "confirm-timeout": Value(
                                        "600",
                                    ),
                                },
                                grants: Grants {
                                    filesystem: {
                                        "/nix/store": Read,
                                        "/nix/var/nix/gcroots": Write,
                                        "/proc/sys/kernel/random": Read,
                                    },
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [
                                        "nix",
                                        "nix-store",
                                        "nix-env",
                                        "readlink",
                                        "systemctl",
                                        "systemd-run",
                                        "journalctl",
                                        "systemd-bless-boot",
                                    ],
                                    keys: [],
                                    audiences: [],
                                    topics: {
                                        TopicName(
                                            "locket:declaration@3",
                                        ): Read,
                                        TopicName(
                                            "locket:switch@3",
                                        ): Write,
                                    },
                                    containers: {},
                                },
                                memory: 67108864,
                            },
                            Name(
                                "object",
                            ): Component {
                                source: Native,
                                world: World {
                                    imports: [
                                        "locket:log/log@1.0.0",
                                        "locket:object/object@1.0.0",
                                    ],
                                    exports: [
                                        "locket:blobstore/types@0.2.0",
                                        "locket:blobstore/container@0.2.0",
                                        "locket:blobstore/blobstore@0.2.0",
                                        "locket:object/object@1.0.0",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {},
                                grants: Grants {
                                    filesystem: {},
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [],
                                    keys: [],
                                    audiences: [],
                                    topics: {},
                                    containers: {},
                                },
                                memory: 0,
                            },
                            Name(
                                "proc",
                            ): Component {
                                source: Native,
                                world: World {
                                    imports: [],
                                    exports: [
                                        "locket:proc/proc@1.0.0",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {},
                                grants: Grants {
                                    filesystem: {},
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [],
                                    keys: [],
                                    audiences: [],
                                    topics: {},
                                    containers: {},
                                },
                                memory: 0,
                            },
                            Name(
                                "reverse-proxy",
                            ): Component {
                                source: Release,
                                world: World {
                                    imports: [
                                        "wasi:sockets/types@0.3.2",
                                        "wasi:http/types@0.3.2",
                                        "wasi:http/handler@0.3.2",
                                        "wasi:http/client@0.3.2",
                                        "wasi:config/store@0.2.0-rc.1",
                                        "wasi:clocks/system-clock@0.3.2",
                                        "wasi:filesystem/types@0.3.2",
                                        "wasi:filesystem/preopens@0.3.2",
                                        "locket:log/log@1.0.0",
                                        "locket:identity/identity@1.0.0",
                                    ],
                                    exports: [
                                        "wasi:cli/run@0.3.2",
                                        "wasi:http/handler@0.3.2",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                ],
                                hostnames: [],
                                settings: {
                                    "account-key": Sealed(
                                        {
                                            Name(
                                                "arm",
                                            ): [
                                                0,
                                                129,
                                                2,
                                                9,
                                                152,
                                                83,
                                                239,
                                                102,
                                                171,
                                                111,
                                                217,
                                                52,
                                                227,
                                                190,
                                                38,
                                                85,
                                                199,
                                                32,
                                                128,
                                                191,
                                                76,
                                                215,
                                                23,
                                                63,
                                                78,
                                                184,
                                                253,
                                                192,
                                                107,
                                                43,
                                                73,
                                                152,
                                                202,
                                                44,
                                                56,
                                                242,
                                                191,
                                                252,
                                                172,
                                                229,
                                                221,
                                                223,
                                                139,
                                                163,
                                                179,
                                                34,
                                                100,
                                                57,
                                                232,
                                                163,
                                                141,
                                                30,
                                                246,
                                                179,
                                                14,
                                                62,
                                                245,
                                                59,
                                                108,
                                                236,
                                                239,
                                                22,
                                                199,
                                                142,
                                                13,
                                                155,
                                                75,
                                                23,
                                                203,
                                                90,
                                                87,
                                                148,
                                                47,
                                                194,
                                                194,
                                                193,
                                                112,
                                                72,
                                                240,
                                                195,
                                                44,
                                                211,
                                                224,
                                                90,
                                                61,
                                                186,
                                                160,
                                                78,
                                                16,
                                                7,
                                                45,
                                                22,
                                                91,
                                                104,
                                                113,
                                                8,
                                                221,
                                                82,
                                                63,
                                                82,
                                                223,
                                                159,
                                                13,
                                                105,
                                                188,
                                                118,
                                                167,
                                                9,
                                                110,
                                                39,
                                                255,
                                                126,
                                                39,
                                                205,
                                                205,
                                                239,
                                                90,
                                                193,
                                                72,
                                                109,
                                                118,
                                                181,
                                                150,
                                                208,
                                                121,
                                                59,
                                                248,
                                                153,
                                                138,
                                                154,
                                                241,
                                                60,
                                                201,
                                                85,
                                                178,
                                                70,
                                                105,
                                                113,
                                                82,
                                                210,
                                                104,
                                                195,
                                                152,
                                                8,
                                                192,
                                                190,
                                                145,
                                                120,
                                                145,
                                                98,
                                                51,
                                                204,
                                                104,
                                                143,
                                                7,
                                                99,
                                                62,
                                                0,
                                                240,
                                                26,
                                                103,
                                                183,
                                                197,
                                                34,
                                                234,
                                                66,
                                                108,
                                                234,
                                                242,
                                                223,
                                                179,
                                                64,
                                                72,
                                                230,
                                                225,
                                                177,
                                                19,
                                                90,
                                                102,
                                                218,
                                                240,
                                                10,
                                                140,
                                                154,
                                                184,
                                                238,
                                                160,
                                                91,
                                                230,
                                                213,
                                                132,
                                                156,
                                                152,
                                                171,
                                                204,
                                                222,
                                                121,
                                                117,
                                                138,
                                                98,
                                                144,
                                                238,
                                                129,
                                                188,
                                                26,
                                                171,
                                                60,
                                                81,
                                                75,
                                                183,
                                                177,
                                                211,
                                                110,
                                                109,
                                                22,
                                                241,
                                                191,
                                                16,
                                                19,
                                                168,
                                                245,
                                                88,
                                                47,
                                                9,
                                                155,
                                                23,
                                                42,
                                                156,
                                                16,
                                                70,
                                                205,
                                                98,
                                                65,
                                                187,
                                                174,
                                                230,
                                                99,
                                                55,
                                                153,
                                                152,
                                                0,
                                                214,
                                                32,
                                                177,
                                                183,
                                                96,
                                                186,
                                                151,
                                                222,
                                                128,
                                                248,
                                                223,
                                                204,
                                                243,
                                                121,
                                                2,
                                                148,
                                                69,
                                                62,
                                                230,
                                            ],
                                            Name(
                                                "exeter",
                                            ): [
                                                0,
                                                129,
                                                2,
                                                34,
                                                193,
                                                217,
                                                76,
                                                48,
                                                200,
                                                70,
                                                77,
                                                56,
                                                58,
                                                247,
                                                1,
                                                91,
                                                39,
                                                232,
                                                108,
                                                129,
                                                159,
                                                184,
                                                190,
                                                134,
                                                107,
                                                254,
                                                21,
                                                212,
                                                216,
                                                148,
                                                194,
                                                121,
                                                161,
                                                239,
                                                6,
                                                163,
                                                1,
                                                141,
                                                5,
                                                196,
                                                171,
                                                150,
                                                169,
                                                1,
                                                135,
                                                119,
                                                97,
                                                197,
                                                79,
                                                63,
                                                30,
                                                155,
                                                164,
                                                247,
                                                117,
                                                35,
                                                2,
                                                130,
                                                75,
                                                60,
                                                138,
                                                76,
                                                53,
                                                111,
                                                69,
                                                6,
                                                132,
                                                130,
                                                116,
                                                203,
                                                251,
                                                247,
                                                127,
                                                20,
                                                233,
                                                215,
                                                203,
                                                216,
                                                237,
                                                144,
                                                101,
                                                3,
                                                108,
                                                179,
                                                13,
                                                28,
                                                231,
                                                6,
                                                164,
                                                63,
                                                193,
                                                7,
                                                29,
                                                210,
                                                208,
                                                208,
                                                91,
                                                20,
                                                187,
                                                186,
                                                208,
                                                109,
                                                62,
                                                55,
                                                115,
                                                33,
                                                41,
                                                138,
                                                119,
                                                103,
                                                137,
                                                248,
                                                158,
                                                73,
                                                229,
                                                122,
                                                143,
                                                128,
                                                221,
                                                209,
                                                214,
                                                97,
                                                9,
                                                243,
                                                206,
                                                64,
                                                38,
                                                139,
                                                89,
                                                189,
                                                103,
                                                202,
                                                191,
                                                160,
                                                189,
                                                28,
                                                188,
                                                253,
                                                228,
                                                147,
                                                99,
                                                37,
                                                127,
                                                235,
                                                145,
                                                85,
                                                96,
                                                143,
                                                44,
                                                205,
                                                44,
                                                169,
                                                58,
                                                8,
                                                208,
                                                205,
                                                112,
                                                25,
                                                135,
                                                236,
                                                103,
                                                242,
                                                191,
                                                210,
                                                102,
                                                55,
                                                37,
                                                227,
                                                43,
                                                161,
                                                18,
                                                240,
                                                163,
                                                102,
                                                1,
                                                152,
                                                149,
                                                79,
                                                15,
                                                24,
                                                113,
                                                173,
                                                160,
                                                26,
                                                79,
                                                179,
                                                21,
                                                16,
                                                226,
                                                184,
                                                80,
                                                41,
                                                64,
                                                239,
                                                217,
                                                54,
                                                168,
                                                24,
                                                231,
                                                241,
                                                47,
                                                165,
                                                168,
                                                57,
                                                65,
                                                218,
                                                244,
                                                223,
                                                203,
                                                65,
                                                145,
                                                175,
                                                196,
                                                201,
                                                157,
                                                254,
                                                158,
                                                115,
                                                32,
                                                51,
                                                122,
                                                137,
                                                202,
                                                173,
                                                97,
                                                75,
                                                83,
                                                232,
                                                158,
                                                224,
                                                216,
                                                43,
                                                144,
                                                183,
                                                7,
                                                85,
                                                38,
                                                39,
                                                164,
                                                4,
                                                52,
                                                81,
                                                193,
                                                32,
                                                110,
                                                171,
                                                102,
                                                32,
                                                3,
                                                174,
                                                2,
                                                16,
                                                195,
                                                88,
                                                111,
                                                95,
                                                55,
                                                139,
                                                190,
                                                153,
                                            ],
                                        },
                                    ),
                                    "acme": Value(
                                        "https://acme-v02.api.letsencrypt.org/directory",
                                    ),
                                    "http": Value(
                                        "80",
                                    ),
                                    "https": Value(
                                        "443",
                                    ),
                                    "relay-access": Value(
                                        "7844",
                                    ),
                                    "relay-https": Value(
                                        "127.0.0.1:7843",
                                    ),
                                    "relay-key": Sealed(
                                        {
                                            Name(
                                                "arm",
                                            ): [
                                                0,
                                                129,
                                                2,
                                                44,
                                                250,
                                                76,
                                                4,
                                                141,
                                                72,
                                                215,
                                                128,
                                                118,
                                                191,
                                                65,
                                                94,
                                                143,
                                                105,
                                                197,
                                                241,
                                                253,
                                                197,
                                                193,
                                                105,
                                                252,
                                                31,
                                                239,
                                                41,
                                                113,
                                                151,
                                                68,
                                                150,
                                                151,
                                                28,
                                                91,
                                                121,
                                                101,
                                                174,
                                                150,
                                                74,
                                                19,
                                                193,
                                                186,
                                                4,
                                                162,
                                                54,
                                                182,
                                                177,
                                                236,
                                                180,
                                                197,
                                                172,
                                                109,
                                                53,
                                                10,
                                                187,
                                                234,
                                                33,
                                                241,
                                                12,
                                                71,
                                                214,
                                                57,
                                                241,
                                                163,
                                                20,
                                                25,
                                                163,
                                                65,
                                                177,
                                                74,
                                                104,
                                                63,
                                                98,
                                                245,
                                                141,
                                                23,
                                                237,
                                                66,
                                                14,
                                                233,
                                                117,
                                                179,
                                                182,
                                                190,
                                                116,
                                                169,
                                                156,
                                                96,
                                                124,
                                                202,
                                                75,
                                                55,
                                                135,
                                                64,
                                                158,
                                                200,
                                                139,
                                                67,
                                                122,
                                                128,
                                                59,
                                                166,
                                                18,
                                                105,
                                                94,
                                                12,
                                                107,
                                                88,
                                                199,
                                                190,
                                                53,
                                                129,
                                                59,
                                                54,
                                                169,
                                                61,
                                                205,
                                                156,
                                                11,
                                                73,
                                                25,
                                                129,
                                                47,
                                                117,
                                                133,
                                                206,
                                                105,
                                                30,
                                                203,
                                                194,
                                                62,
                                                145,
                                                140,
                                                78,
                                                40,
                                                167,
                                                152,
                                                46,
                                                93,
                                                209,
                                                222,
                                                36,
                                                27,
                                                180,
                                                222,
                                                143,
                                                219,
                                                89,
                                                178,
                                                189,
                                                206,
                                                64,
                                                63,
                                                64,
                                                227,
                                                231,
                                                71,
                                                11,
                                                163,
                                                226,
                                                171,
                                                194,
                                                135,
                                                34,
                                                208,
                                                118,
                                                160,
                                                173,
                                                188,
                                                86,
                                                170,
                                                82,
                                                232,
                                                217,
                                                48,
                                                163,
                                                72,
                                                78,
                                                230,
                                                174,
                                                129,
                                                152,
                                                58,
                                                6,
                                                200,
                                                56,
                                                14,
                                                204,
                                                94,
                                                28,
                                                203,
                                                176,
                                                168,
                                                183,
                                                134,
                                                115,
                                                32,
                                                216,
                                                143,
                                                9,
                                                63,
                                                2,
                                                174,
                                                31,
                                                70,
                                                196,
                                                237,
                                                107,
                                                249,
                                                27,
                                                201,
                                                118,
                                                141,
                                                168,
                                                117,
                                                51,
                                                14,
                                                227,
                                                101,
                                                62,
                                                186,
                                                141,
                                                68,
                                                188,
                                                59,
                                                207,
                                                161,
                                                230,
                                                238,
                                                225,
                                                121,
                                                221,
                                                6,
                                                100,
                                                0,
                                                27,
                                                36,
                                                226,
                                                208,
                                                167,
                                                229,
                                                9,
                                                56,
                                                74,
                                                111,
                                                187,
                                                209,
                                                207,
                                                110,
                                                142,
                                                104,
                                                240,
                                                252,
                                                153,
                                                10,
                                                217,
                                                12,
                                                89,
                                                63,
                                                229,
                                            ],
                                            Name(
                                                "exeter",
                                            ): [
                                                0,
                                                129,
                                                2,
                                                125,
                                                221,
                                                139,
                                                94,
                                                134,
                                                71,
                                                18,
                                                111,
                                                32,
                                                94,
                                                176,
                                                90,
                                                27,
                                                149,
                                                222,
                                                234,
                                                199,
                                                241,
                                                154,
                                                31,
                                                9,
                                                77,
                                                248,
                                                238,
                                                38,
                                                197,
                                                151,
                                                156,
                                                110,
                                                188,
                                                111,
                                                105,
                                                55,
                                                250,
                                                21,
                                                40,
                                                141,
                                                79,
                                                29,
                                                107,
                                                170,
                                                234,
                                                139,
                                                139,
                                                254,
                                                116,
                                                102,
                                                152,
                                                239,
                                                216,
                                                110,
                                                159,
                                                226,
                                                11,
                                                70,
                                                16,
                                                182,
                                                33,
                                                35,
                                                158,
                                                212,
                                                90,
                                                190,
                                                174,
                                                207,
                                                214,
                                                166,
                                                73,
                                                50,
                                                210,
                                                156,
                                                18,
                                                3,
                                                13,
                                                96,
                                                217,
                                                75,
                                                51,
                                                195,
                                                97,
                                                242,
                                                36,
                                                159,
                                                119,
                                                158,
                                                156,
                                                184,
                                                120,
                                                207,
                                                62,
                                                187,
                                                105,
                                                76,
                                                78,
                                                81,
                                                29,
                                                151,
                                                199,
                                                169,
                                                235,
                                                111,
                                                132,
                                                219,
                                                62,
                                                91,
                                                195,
                                                18,
                                                113,
                                                153,
                                                10,
                                                187,
                                                72,
                                                168,
                                                193,
                                                118,
                                                19,
                                                177,
                                                231,
                                                220,
                                                183,
                                                150,
                                                20,
                                                233,
                                                177,
                                                102,
                                                46,
                                                204,
                                                103,
                                                250,
                                                23,
                                                37,
                                                203,
                                                16,
                                                76,
                                                100,
                                                13,
                                                16,
                                                203,
                                                153,
                                                181,
                                                116,
                                                156,
                                                83,
                                                242,
                                                46,
                                                137,
                                                253,
                                                55,
                                                72,
                                                124,
                                                209,
                                                28,
                                                177,
                                                94,
                                                83,
                                                226,
                                                98,
                                                196,
                                                64,
                                                126,
                                                25,
                                                122,
                                                145,
                                                42,
                                                62,
                                                112,
                                                138,
                                                209,
                                                163,
                                                75,
                                                251,
                                                48,
                                                9,
                                                240,
                                                66,
                                                40,
                                                37,
                                                155,
                                                106,
                                                52,
                                                30,
                                                171,
                                                1,
                                                141,
                                                253,
                                                64,
                                                128,
                                                11,
                                                190,
                                                5,
                                                57,
                                                222,
                                                198,
                                                217,
                                                25,
                                                185,
                                                25,
                                                208,
                                                249,
                                                209,
                                                52,
                                                238,
                                                95,
                                                90,
                                                38,
                                                213,
                                                180,
                                                64,
                                                105,
                                                45,
                                                22,
                                                27,
                                                51,
                                                218,
                                                219,
                                                212,
                                                46,
                                                78,
                                                98,
                                                149,
                                                246,
                                                53,
                                                106,
                                                234,
                                                215,
                                                244,
                                                0,
                                                224,
                                                158,
                                                112,
                                                164,
                                                163,
                                                60,
                                                220,
                                                117,
                                                28,
                                                239,
                                                98,
                                                19,
                                                230,
                                                70,
                                                238,
                                                33,
                                                76,
                                                44,
                                                58,
                                                98,
                                                12,
                                                136,
                                                1,
                                                73,
                                                212,
                                                209,
                                                225,
                                                245,
                                                141,
                                                112,
                                            ],
                                        },
                                    ),
                                },
                                grants: Grants {
                                    filesystem: {},
                                    state: true,
                                    sockets: Sockets {
                                        listen: [
                                            80,
                                            443,
                                        ],
                                        loopback: [
                                            7844,
                                        ],
                                        connect: [
                                            "127.0.0.1:7843",
                                        ],
                                        hostnames: true,
                                    },
                                    http: [
                                        acme-v02.api.letsencrypt.org,
                                    ],
                                    proc: [],
                                    keys: [
                                        "account-key",
                                        "relay-key",
                                    ],
                                    audiences: [],
                                    topics: {
                                        TopicName(
                                            "locket:certificate@3",
                                        ): Write,
                                        TopicName(
                                            "locket:declaration@3",
                                        ): Read,
                                        TopicName(
                                            "locket:order@2",
                                        ): Write,
                                    },
                                    containers: {},
                                },
                                memory: 268435456,
                            },
                            Name(
                                "secrets",
                            ): Component {
                                source: Release,
                                world: World {
                                    imports: [
                                        "wasi:config/store@0.2.0-rc.1",
                                        "wasi:clocks/system-clock@0.3.2",
                                        "wasi:filesystem/types@0.3.2",
                                        "wasi:filesystem/preopens@0.3.2",
                                        "locket:identity/identity@1.0.0",
                                    ],
                                    exports: [
                                        "wasi:cli/run@0.3.2",
                                        "locket:secrets/opener@1.0.0",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {},
                                grants: Grants {
                                    filesystem: {
                                        "/run/secrets": Write,
                                    },
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [],
                                    keys: [],
                                    audiences: [],
                                    topics: {},
                                    containers: {},
                                },
                                memory: 67108864,
                            },
                            Name(
                                "site",
                            ): Component {
                                source: Store(
                                    Built {
                                        path: StorePath(
                                            "/nix/store/d8555avyw4dhj5fwg2ip9c0glrxgxs8s-site",
                                        ),
                                        derivation: Derivation {
                                            path: StorePath(
                                                "/nix/store/dpwr4m3frkjnzy0n4bmcyrd66kr74cgc-site.drv",
                                            ),
                                            platform: Aarch64Linux,
                                        },
                                    },
                                ),
                                world: World {
                                    imports: [],
                                    exports: [
                                        "wasi:http/handler@0.3.2",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "exeter",
                                    ),
                                ],
                                hostnames: [
                                    Hostname(
                                        "example.org",
                                    ),
                                ],
                                settings: {},
                                grants: Grants {
                                    filesystem: {},
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [],
                                    keys: [],
                                    audiences: [],
                                    topics: {},
                                    containers: {},
                                },
                                memory: 67108864,
                            },
                            Name(
                                "ssh",
                            ): Component {
                                source: Native,
                                world: World {
                                    imports: [],
                                    exports: [
                                        "locket:ssh/ssh@1.0.0",
                                    ],
                                },
                                hosts: [
                                    Name(
                                        "arm",
                                    ),
                                    Name(
                                        "exeter",
                                    ),
                                    Name(
                                        "mac",
                                    ),
                                ],
                                hostnames: [],
                                settings: {},
                                grants: Grants {
                                    filesystem: {},
                                    state: false,
                                    sockets: Sockets {
                                        listen: [],
                                        loopback: [],
                                        connect: [],
                                        hostnames: false,
                                    },
                                    http: [],
                                    proc: [],
                                    keys: [],
                                    audiences: [],
                                    topics: {},
                                    containers: {},
                                },
                                memory: 0,
                            },
                        },
                        topics: {
                            TopicName(
                                "locket:build@2",
                            ): Period(
                                2592000,
                            ),
                            TopicName(
                                "locket:certificate@3",
                            ): Period(
                                7776000,
                            ),
                            TopicName(
                                "locket:declaration@3",
                            ): Forever,
                            TopicName(
                                "locket:diagnostic@3",
                            ): Period(
                                2592000,
                            ),
                            TopicName(
                                "locket:order@2",
                            ): Period(
                                7776000,
                            ),
                            TopicName(
                                "locket:status@4",
                            ): Compact,
                            TopicName(
                                "locket:switch@3",
                            ): Period(
                                2592000,
                            ),
                        },
                    },
                    machines: {},
                    buckets: {
                        Account {
                            vendor: Name(
                                "google-cloud",
                            ),
                            name: "acme",
                            at: Command {
                                file: "",
                            },
                        }: [
                            Bucket {
                                host: "exeter",
                                name: "backup",
                                writer: "component:secrets@exeter",
                                key: "{\"alg\":\"ES256\",\"crv\":\"P-256\",\"kid\":\"N0SjErjCSBtenNK-oCLDTIA-_-yhelK6i3I_FeAbjHo\",\"kty\":\"EC\",\"use\":\"sig\",\"x\":\"Lj3fC7KQCTbcP9ys7hCX_dWTZu84sv6FgopQFTf4NcQ\",\"y\":\"Nm1t78kfxJ931aHpdRCAUk_LGRmLHmOyAJ9vwjCcRbs\"}",
                                issuer: "https://relay.example.org",
                                directory: "/run/secrets/buckets/backup",
                            },
                        ],
                    },
                    notes: [],
                },
            )
        "#]].assert_debug_eq(&Fixture::new().declare());
    }

    #[test]
    fn the_declaration_is_a_function_of_the_files_and_what_exists() {
        assert_eq!(Fixture::new().declare(), Fixture::new().declare());
    }

    #[test]
    fn a_locket_needs_a_log_host() {
        let mut fixture = Fixture::new();
        fixture.host(&EXETER).roles.remove(&Role::Log);
        assert_eq!(fixture.declare(), Err(Error::NoLogs));
    }

    #[test]
    fn each_hosts_platform_needs_a_builder() {
        let mut fixture = Fixture::new();
        fixture.host(&MAC).roles.remove(&Role::Builder);
        assert_eq!(fixture.declare(), Err(Error::Unbuildable(MAC)));
    }

    #[test]
    fn apps_need_a_builder() {
        let mut fixture = Fixture::new();
        for host in [ARM, EXETER, MAC] {
            fixture.host(&host).roles.remove(&Role::Builder);
        }
        assert_eq!(apps(fixture.locket()), Err(Error::NoBuilder));
    }

    #[test]
    fn an_app_is_built_on_the_first_platform_of_a_builder() {
        let mut fixture = Fixture::new();
        let source = |platform| {
            let reference = SOURCE.to_owned();
            Ok(BTreeMap::from([(
                SITE,
                Source {
                    reference,
                    platform,
                },
            )]))
        };
        assert_eq!(apps(fixture.locket()), source(Platform::Aarch64Linux));
        fixture.host(&ARM).roles.remove(&Role::Builder);
        assert_eq!(apps(fixture.locket()), source(Platform::X86_64Linux));
    }

    #[test]
    fn an_app_may_not_take_a_components_name() {
        for name in [NIXOS, Name::from_static(native::LOG)] {
            let mut fixture = Fixture::new();
            let site = fixture.locket().apps.remove(&SITE).expect("the app");
            fixture.locket().apps.insert(name.clone(), site);
            assert_eq!(fixture.declare(), Err(Error::Reserved(name)));
        }
    }

    #[test]
    fn an_apps_component_toml_may_not_state_runs() {
        let mut fixture = Fixture::new();
        let flake = fixture
            .evaluated
            .apps
            .get_mut(&SITE)
            .expect("the app's flake");
        flake.component = Some("memory = \"1 MiB\"\nruns = [\"nixos\"]\n".to_owned());
        assert_eq!(fixture.declare(), Err(Error::Runs(SITE)));
    }

    #[test]
    fn a_hostname_is_served_once() {
        let mut apps = Fixture::new();
        let mirror = apps.locket().apps[&SITE].clone();
        apps.locket()
            .apps
            .insert(Name::from_static("mirror"), mirror);
        let mut modules = Fixture::new();
        let site = modules.evaluation(&ARM).hostnames["site.example.org"].clone();
        let hostnames = &mut modules.evaluation(&MAC).hostnames;
        hostnames.insert(Hostname::from_static("site.example.org"), site);
        let mut both = Fixture::new();
        let app = both.locket().apps.get_mut(&SITE).expect("the app");
        app.hostnames
            .push(Hostname::from_static("mail.example.org"));
        for (fixture, name) in [
            (apps, HOSTNAME),
            (modules, Hostname::from_static("site.example.org")),
            (both, Hostname::from_static("mail.example.org")),
        ] {
            assert_eq!(fixture.declare(), Err(Error::ServedTwice(name)));
        }
    }

    #[test]
    fn a_hostname_served_at_the_edge_needs_an_edge() {
        let mut fixture = Fixture::new();
        fixture.host(&EXETER).roles.remove(&Role::Edge);
        let edgeless = Error::Edgeless(Hostname::from_static("site.example.org"));
        assert_eq!(fixture.declare(), Err(edgeless));
    }

    #[test]
    fn no_module_serves_port_80() {
        let mut fixture = Fixture::new();
        let site = fixture
            .evaluation(&ARM)
            .hostnames
            .get_mut("site.example.org");
        site.expect("arm's hostname").ports.insert(80, 3000);
        let redirected = Error::Redirected(Hostname::from_static("site.example.org"));
        assert_eq!(fixture.declare(), Err(redirected));
    }

    #[test]
    fn a_served_hostname_states_no_address_record() {
        let mut fixture = Fixture::new();
        let mail = fixture
            .evaluation(&EXETER)
            .hostnames
            .get_mut("mail.example.org");
        let address = evaluated::Stated {
            kind: Kind::A,
            value: "203.0.113.7".to_owned(),
        };
        mail.expect("exeter's hostname").records.push(address);
        let addressed = Error::Addressed(Hostname::from_static("mail.example.org"));
        assert_eq!(fixture.declare(), Err(addressed));
    }

    #[test]
    fn a_topic_is_stated_once() {
        let mut fixture = Fixture::new();
        let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
        nixos
            .component
            .topics
            .insert(Status::TOPIC, Retention::Compact);
        assert_eq!(fixture.declare(), Err(Error::StatedTwice(Status::TOPIC)));
    }

    #[test]
    fn a_component_states_no_setting_locket_gives() {
        let mut fixture = Fixture::new();
        let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
        nixos
            .component
            .settings
            .insert("host".to_owned(), "exeter".to_owned());
        let settled = Error::Settled {
            component: NIXOS,
            setting: "host".to_owned(),
        };
        assert_eq!(fixture.declare(), Err(settled));
    }

    #[test]
    fn every_host_has_a_credential() {
        let mut fixture = Fixture::new();
        fixture.keys.credentials.remove(&MAC);
        assert_eq!(fixture.declare(), Err(Error::Unkeyed(MAC)));
    }

    #[test]
    fn a_machines_vendor_has_a_provider() {
        let mut fixture = Fixture::new();
        let vendor = Name::from_static("absent");
        fixture.host(&MAC).machine = Some(Machine {
            vendor: vendor.clone(),
            account: Accounted::Host(EXETER),
            settings: serde_json::Map::new(),
        });
        let unprovided = Error::Unprovided { host: MAC, vendor };
        assert_eq!(fixture.declare(), Err(unprovided));
    }

    #[test]
    fn an_import_is_routed_to_one_exporter() {
        let mut fixture = Fixture::new();
        let interface = "locket:absent/absent@1.0.0".to_owned();
        let secrets = fixture.release.get_mut(&SECRETS).expect("secrets");
        secrets.world.imports.push(interface.clone());
        let unrouted = Error::Unrouted {
            component: SECRETS,
            interface,
        };
        assert_eq!(fixture.declare(), Err(unrouted));
    }

    #[test]
    fn a_component_runs_only_on_stated_hosts() {
        let mut fixture = Fixture::new();
        let studio = Name::from_static("studio");
        fixture.locket().apps.get_mut(&SITE).expect("the app").hosts = vec![studio.clone()];
        let unknown = Error::UnknownHost {
            component: SITE,
            host: studio,
        };
        assert_eq!(fixture.declare(), Err(unknown));
    }

    #[test]
    fn a_granted_topic_is_a_stated_topic() {
        let mut fixture = Fixture::new();
        let topic = TopicName::from_static("locket:absent@1");
        let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
        let granted = &mut nixos.component.grants.topics;
        granted.insert(topic.clone(), Mode::Read);
        let unknown = Error::UnknownTopic {
            component: NIXOS,
            topic,
        };
        assert_eq!(fixture.declare(), Err(unknown));
    }

    #[test]
    fn native_components_run_on_every_host() {
        let declared = Fixture::new().declare().expect("the fixture's declaration");
        for (name, ..) in native::components([]) {
            assert_eq!(
                declared
                    .declaration(&Keys::default(), &[])
                    .expect("the declaration")
                    .components[&name]
                    .hosts,
                [ARM, EXETER, MAC]
            );
        }
    }

    #[test]
    fn release_components_run_where_their_runs_place_them() {
        let declared = Fixture::new().declare().expect("the fixture's declaration");
        let released = (declared
            .declaration(&Keys::default(), &[])
            .expect("the declaration")
            .components
            .into_iter())
        .filter(|(_, component)| component.source == declaration::Source::Release);
        let placed: BTreeMap<Name, Vec<Name>> = released
            .map(|(name, component)| (name, component.hosts))
            .collect();
        let stated = BTreeMap::from([
            (HYPERVISOR, vec![MAC]),
            (Name::from_static("nix"), vec![ARM, EXETER, MAC]),
            (Name::from_static("nix-darwin"), vec![MAC]),
            (NIXOS, vec![ARM, EXETER]),
            (PROXY, vec![ARM, EXETER]),
            (SECRETS, vec![ARM, EXETER, MAC]),
        ]);
        assert_eq!(placed, stated);
    }

    #[test]
    fn a_host_nix_did_not_evaluate_runs_its_image() {
        let mut fixture = Fixture::new();
        let hosts = fixture.evaluated.hosts.get_mut(&FIXTURE);
        hosts.expect("the fixture's hosts").remove(&MAC);
        let declared = fixture.declare().expect("the fixture's declaration");
        let image = declaration::Host {
            id: fixture.keys.credentials[&MAC].seed().id(),
            platform: Platform::Aarch64Darwin,
            system: None,
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        };
        assert_eq!(
            declared
                .declaration(&Keys::default(), &[])
                .expect("the declaration")
                .hosts[&MAC],
            image
        );
        let (secrets, _) = fixture.manifest().secrets().expect("the secrets");
        assert!(secrets.iter().all(|secret| secret.host != MAC));
    }

    #[test]
    fn a_bucket_is_stated_once_per_host() {
        let mut fixture = Fixture::new();
        fixture.host(&EXETER).objects = Some(Objects {
            vendor: GOOGLE_CLOUD,
            account: "acme".to_owned(),
            bucket: "backup".to_owned(),
        });
        let twice = Error::BucketTwice {
            host: EXETER,
            bucket: "backup".to_owned(),
        };
        assert_eq!(fixture.declare(), Err(twice));
    }

    #[test]
    fn a_bucket_writer_is_issued_tokens_at_the_lockets_relay() {
        let declared = Fixture::new().declare().expect("the fixture's declaration");
        let buckets = declared.buckets.values().flatten();
        let issuers: BTreeSet<&str> = buckets.map(|bucket| bucket.issuer.as_str()).collect();
        assert_eq!(issuers, BTreeSet::from(["https://relay.example.org"]));
    }

    #[test]
    fn a_granted_key_is_sealed_to_each_host_as_the_key_identity_signs_with_by_its_name() {
        let fixture = Fixture::new();
        let declared = fixture.declare().expect("the fixture's declaration");
        let proxy = &declared
            .declaration(&Keys::default(), &[])
            .expect("the declaration")
            .components[&PROXY];
        for key in &proxy.grants.keys {
            let Some(Setting::Sealed(sealed)) = proxy.settings.get(key) else {
                panic!("`{key}` is no sealed setting");
            };
            assert_eq!(
                sealed.keys().collect::<Vec<_>>(),
                proxy.hosts.iter().collect::<Vec<_>>()
            );
            for (host, bytes) in sealed {
                let seed = fixture.keys.credentials[host].seed();
                let opened = Setting::open(seed, PROXY.as_str(), key, bytes).expect("it opens");
                let held = p256::ecdsa::SigningKey::from_pkcs8_pem(&opened).expect("a P-256 key");
                let named = seed.component(&PROXY).named_p256_key(key);
                assert_eq!(held.verifying_key(), named.verifying_key());
            }
        }
    }

    #[test]
    fn a_key_is_not_named_as_a_stated_setting() {
        let mut fixture = Fixture::new();
        let proxy = fixture.release.get_mut(&PROXY).expect("the edge's proxy");
        let key = proxy.component.grants.keys[0].clone();
        proxy
            .component
            .settings
            .insert(key.clone(), "stated".to_owned());
        let settled = Error::Settled {
            component: PROXY,
            setting: key,
        };
        assert_eq!(fixture.declare(), Err(settled));
    }

    #[test]
    fn a_bucket_writer_needs_the_lockets_relay_to_issue_its_tokens() {
        let mut fixture = Fixture::new();
        fixture.locket().relay = None;
        assert_eq!(fixture.declare(), Err(Error::Unissued(EXETER)));
    }

    #[test]
    fn an_object_hosts_bucket_becomes_its_objects() {
        let mut fixture = Fixture::new();
        fixture.host(&EXETER).objects = Some(Objects {
            vendor: GOOGLE_CLOUD,
            account: "acme".to_owned(),
            bucket: "objects".to_owned(),
        });
        let declared = fixture.declare().expect("the fixture's declaration");
        let objects = declaration::Objects {
            url: "gs://acme-fixture-exeter-objects".to_owned(),
            audience: "https://iam.googleapis.com/fixture".to_owned(),
        };
        let access = BucketAccess {
            host: EXETER.to_string(),
            name: "objects".to_owned(),
            url: objects.url.clone(),
            audience: objects.audience.clone(),
            environment: Vec::new(),
            files: Vec::new(),
        };
        let declaration = (declared.declaration(&fixture.keys, &[access])).expect("the access");
        assert_eq!(declaration.hosts[&EXETER].objects, Some(objects));
    }

    #[test]
    fn an_access_to_a_bucket_not_declared_is_refused() {
        let fixture = Fixture::new();
        let declared = fixture.declare().expect("the fixture's declaration");
        let access = BucketAccess {
            host: EXETER.to_string(),
            name: "elsewhere".to_owned(),
            url: "gs://elsewhere".to_owned(),
            audience: "https://iam.googleapis.com/fixture".to_owned(),
            environment: Vec::new(),
            files: Vec::new(),
        };
        let unknown = Error::UnknownBucket {
            host: EXETER.to_string(),
            bucket: "elsewhere".to_owned(),
        };
        assert_eq!(declared.declaration(&fixture.keys, &[access]), Err(unknown));
    }

    #[test]
    fn the_commands_kernel_runs_each_accounts_provider() {
        let mut fixture = Fixture::new();
        let deployer = Name::from_static("deployer");
        let stated = Stated {
            world: World::default(),
            component: "memory = \"1 MiB\"\nruns = [\"command\"]\n"
                .parse()
                .expect("its file"),
        };
        fixture.release.insert(deployer.clone(), stated);
        let tokens = BTreeMap::from([
            (CLOUDFLARE, "cloudflare-token".to_owned()),
            (GOOGLE_CLOUD, "google-token".to_owned()),
        ]);
        let run = command(&fixture.files, &fixture.release, &tokens).expect("the command's");
        let token = |name: &Name| run[name].settings.get("token").cloned();
        assert_eq!(
            run.keys().collect::<Vec<_>>(),
            [&CLOUDFLARE, &deployer, &GOOGLE_CLOUD]
        );
        let value = |token: &str| Some(Setting::Value(token.to_owned()));
        assert_eq!(token(&CLOUDFLARE), value("cloudflare-token"));
        assert_eq!(token(&GOOGLE_CLOUD), value("google-token"));
        assert_eq!(token(&deployer), None);
    }

    #[test]
    fn only_an_edge_admits_ports_from_the_internet() {
        let mut fixture = Fixture::new();
        for host in [ARM, EXETER] {
            fixture.host(&host).machine = Some(Machine {
                vendor: GOOGLE_CLOUD,
                account: Accounted::Account("acme".to_owned()),
                settings: serde_json::Map::new(),
            });
        }
        let declared = fixture.declare().expect("the fixture's declaration");
        let acme = fixture.files.account(&GOOGLE_CLOUD, "acme").expect("acme");
        let machines = declared.machines[acme].iter();
        let ports: BTreeMap<&str, &Ports> = machines
            .map(|machine| (machine.host.as_str(), &machine.ports))
            .collect();
        let closed = Ports {
            tcp: Vec::new(),
            udp: Vec::new(),
        };
        let edge = Ports {
            tcp: vec![25, 80, 443, 8443],
            udp: vec![23566],
        };
        assert_eq!(ports, BTreeMap::from([("arm", &closed), ("exeter", &edge)]));
    }

    #[test]
    fn the_proxy_runs_on_edges_and_hosts_serving_hostnames() {
        let declared = Fixture::new().declare().expect("the fixture's declaration");
        assert_eq!(
            declared
                .declaration(&Keys::default(), &[])
                .expect("the declaration")
                .components[&PROXY]
                .hosts,
            [ARM, EXETER]
        );
    }
}
