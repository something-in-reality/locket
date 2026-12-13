//! The declaration computed from the files, nix's evaluation and the keys derived from the root
//! key; the resources each provider must provide; and the components the operator's kernel runs.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Credential, Seed};
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use schema::declaration::{self, Declaration, Platform, Setting};
use schema::edge::{self, Table};
use schema::interface::OPENER;
use schema::provider::dns::Kind;
use schema::provider::{bucket, machine};
use schema::{Hostname, Name, Retention, TopicName, native, setting};

use crate::secrets::{self, Note};
use crate::{
    Account, Class, Component, Definition, Error, Evaluated, Evaluation, Files, Locket, Manifest,
    Place, Role,
};

/// The keys derived from the root key for a declaration: each host's credential, each sealed
/// file a host reads ([`secrets`](crate::secrets())), sealed to that host, and the locket's seed,
/// from which the key of each hostname's certificate and of the ACME account are derived. The
/// sealed files are keyed by the component that places them and its setting, and contain the
/// bytes sealed to each host.
#[derive(Debug, Default)]
pub struct Keys {
    /// Each host's credential. The host's id is derived from its seed, and a provider writes the
    /// credential into the machine it creates.
    pub credentials: BTreeMap<Name, Credential<identity::Host>>,
    /// Each sealed file a host reads, sealed to that host.
    pub sealed: BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>,
    /// The locket's seed, or `None` to seal no certificate's key.
    pub locket: Option<Seed<identity::Locket>>,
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
    /// The bucket in which each host with the role `object` stores its objects, by host.
    objects: BTreeMap<Name, String>,
    /// The notes about the files for a person to read.
    pub notes: Vec<Note>,
}

/// Returns the platform each app of `locket` is built on, keyed by the app's name: the first
/// platform of a builder, in [`Platform`]'s order.
///
/// # Errors
///
/// Returns [`Error::NoBuilder`] if the locket has apps but no builder.
pub fn apps(locket: &Locket) -> Result<BTreeMap<Name, Platform>, Error> {
    let builders = platforms(locket);
    let mut apps = BTreeMap::new();
    for name in locket.apps.keys() {
        let platform = *builders.first().ok_or(Error::NoBuilder)?;
        apps.insert(name.clone(), platform);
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
    release: &BTreeMap<Name, Definition>,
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
fn commands(files: &Files, name: &Name, stated: &Definition) -> bool {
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

/// Returns the hosts of `locket` that each component of `release` runs on, according to its
/// `runs`: each host of a class or a role it lists.
pub(crate) fn placements(
    locket: &Locket,
    release: &BTreeMap<Name, Definition>,
) -> BTreeMap<Name, Vec<Name>> {
    release
        .iter()
        .map(|(component, stated)| {
            let runs = &stated.component.runs;
            let hosts = locket.hosts.iter().filter(|(_, host)| {
                runs.contains(&Place::Class(Class::from(host.platform)))
                    || host
                        .roles
                        .iter()
                        .any(|&role| runs.contains(&Place::Role(role)))
            });
            let hosts = hosts.map(|(name, _)| name.clone()).collect();
            (component.clone(), hosts)
        })
        .collect()
}

impl Manifest<'_> {
    /// Returns the declaration of the locket `locket` of `files`, computed with `release` (the
    /// settings of each component of locket's release), `evaluated` (nix's output for the hosts and
    /// the apps) and `keys`. Also returns the machines each vendor must provide and the notes about
    /// the files. The declaration's serial is 0; the command replaces it with the serial after the
    /// running declaration's, which it learns from the hosts.
    ///
    /// Each host is declared with its system from `evaluated`, as a store path and the derivation
    /// that builds it. A host missing from `evaluated` runs its image, serves no hostname, and reads
    /// no sealed file. A component of the release runs on each host that its `runs` places it on. An
    /// app runs from its build's output where the locket's file places it. Each native component
    /// runs on every host. A host's `locket.serve` is its [`serve`](declaration::Host::serve),
    /// which the edges serve. The key of each served hostname's certificate is sealed to its
    /// holders, and the ACME account's to the orderer, as settings of `edge` ([`certify`]).
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoLogs`] if no host has the role `log`, [`Error::Unbuildable`] for a host
    /// whose platform has no builder, [`Error::Reserved`] for an app with the name of a component of
    /// locket, [`Error::Runs`] for an app whose `component.toml` sets `runs`, [`Error::Sockets`]
    /// for an app granted sockets, the errors of [`networks`] for the served hostnames,
    /// [`Error::Served`] for hostnames that form no port table ([`Table::of`]),
    /// [`Error::StatedTwice`] for a topic declared twice, [`Error::Settled`] for a setting that
    /// locket provides, [`Error::Unset`] for a grant of a setting that has no value, the errors of
    /// [`secrets`](crate::secrets()), [`Error::Unkeyed`] for a host with no credential in `keys`,
    /// [`Error::Unprovided`] for a machine whose vendor no component provides, and the errors of
    /// [`routed`].
    pub fn declare(&self, keys: &Keys) -> Result<Declared, Error> {
        let Manifest {
            files,
            locket,
            release,
            evaluated,
        } = *self;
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
        let (secrets, mut notes) = self.secrets()?;
        let mut sealed = secrets::settings(&secrets, &keys.sealed);
        networks(locket, &evaluations)?;
        let placements = placements(locket, release);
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
            if component.grants.sockets {
                return Err(Error::Sockets(name.clone()));
            }
            produce(&component.topics)?;
            let stated = Definition {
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
            .flat_map(|component: &declaration::Component| {
                component.grants.containers.keys().cloned()
            })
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
                    Some(evaluation) if host.roles.contains(&Role::Edge) => {
                        evaluation.firewall.clone()
                    }
                    _ => machine::Ports {
                        tcp: Vec::new(),
                        udp: Vec::new(),
                    },
                };
                let account = locket.account(&files.accounts, name, made)?;
                let settings = toml::Value::try_from(&made.options.settings)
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
                serve: evaluation
                    .map(|evaluation| evaluation.served())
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
        let mut declaration = Declaration {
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
        let table = Table::of(&declaration)?;
        certify(&mut declaration, &table, keys)?;
        routed(&declaration)?;
        notes.sort();
        let objects = (locket.hosts.iter())
            .filter(|(_, host)| host.roles.contains(&Role::Object))
            .filter_map(|(name, host)| {
                let objects = host.objects.as_ref()?;
                Some((name.clone(), objects.options.bucket.clone()))
            })
            .collect();
        Ok(Declared {
            declaration,
            machines,
            buckets,
            objects,
            notes,
        })
    }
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
    release: &BTreeMap<Name, Definition>,
    placements: &BTreeMap<Name, Vec<Name>>,
    evaluations: &BTreeMap<&Name, &Evaluation>,
    components: &BTreeMap<Name, declaration::Component>,
    keys: &Keys,
) -> Result<BTreeMap<Account, Vec<bucket::Bucket>>, Error> {
    let issuer = locket.relay_url().as_ref().map(identity::issuer);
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
            let account = provided(&objects.vendor, &objects.options.account)?;
            let bucket = &objects.options.bucket;
            if !named.insert(bucket.clone()) {
                return Err(Error::BucketTwice {
                    host: name.clone(),
                    bucket: bucket.clone(),
                });
            }
            let writer = Name::from_static(native::OBJECT);
            buckets
                .entry(account)
                .or_default()
                .push(written(&writer, bucket, ""));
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
            if self.objects.get(&host) == Some(&access.name) {
                let stated = (declaration.hosts.get_mut(&host)).expect("a declared host");
                stated.objects = Some(declaration::Objects {
                    url: access.url.clone(),
                    audience: access.audience.clone(),
                });
                continue;
            }
            let writer = match bucket.writer.parse() {
                Ok(schema::Principal::Component(writer)) => writer.component,
                _ => unreachable!("a declared bucket's writer is a component"),
            };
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
    stated: &Definition,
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

/// Checks the hostnames that the locket's apps and its hosts' modules serve, with the hosts as
/// `evaluations` describes them: the edges must serve them, and no module may declare an address
/// record for a served hostname. That each is served once, and how, is the port table's to
/// check ([`Table::of`]).
///
/// # Errors
///
/// Returns [`Error::Edgeless`] for a module's hostname, or the locket's relay, if no host is an
/// edge; and [`Error::Addressed`] for an `A` or `AAAA` record that a module declares for a
/// served hostname.
fn networks(locket: &Locket, evaluations: &BTreeMap<&Name, &Evaluation>) -> Result<(), Error> {
    let apps = locket.apps.values().flat_map(|app| app.hostnames.iter());
    let modules: Vec<&Hostname> = evaluations
        .values()
        .flat_map(|evaluation| evaluation.serve.iter())
        .filter(|(_, ports)| !ports.is_empty())
        .map(|(name, _)| name)
        .collect();
    if locket.with(Role::Edge).next().is_none() {
        let module = modules.first().map(|name| (*name).clone());
        if let Some(name) = module.or_else(|| locket.relay.clone()) {
            return Err(Error::Edgeless(name));
        }
    }
    let served: BTreeSet<&Hostname> = apps.chain(modules).collect();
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

/// The component that serves the locket's hostnames and holds their certificates' keys.
const EDGE: Name = Name::from_static("edge");

/// The setting of `edge` that holds the ACME account's key, on the orderer.
pub(crate) const ACCOUNT_KEY: &str = "account-key";

/// Returns the setting of `edge` that holds the key of the certificate of `name`.
pub(crate) fn certificate_key(name: &Hostname) -> String {
    format!("key:{name}")
}

/// Seals, as settings of `edge`, the key of the certificate of each hostname of `table` to each
/// of its [`holders`](edge::holders), as the setting [`certificate_key`], and the ACME account's
/// key to the [`orderer`](edge::orderer), as the setting [`ACCOUNT_KEY`]. Each key is derived
/// from the locket's key by its name, `certificate <hostname>` or `acme`, and is encoded as
/// PKCS #8 in PEM. Seals nothing without the locket's key in `keys`, or without `edge`.
///
/// # Errors
///
/// Returns [`Error::Unkeyed`] for a holder with no credential in `keys`.
fn certify(declaration: &mut Declaration, table: &Table, keys: &Keys) -> Result<(), Error> {
    let Some(locket) = &keys.locket else {
        return Ok(());
    };
    let pem = |key: p256::ecdsa::SigningKey| {
        let pem = key.to_pkcs8_pem(LineEnding::LF);
        pem.expect("a P-256 key encodes as PKCS #8").to_string()
    };
    let mut held = Vec::new();
    for name in table.names() {
        let key = pem(locket.named_p256_key(&format!("certificate {name}")));
        for host in edge::holders(declaration, name) {
            held.push((certificate_key(name), host.clone(), key.clone()));
        }
    }
    if let Some(orderer) = edge::orderer(declaration) {
        let key = pem(locket.named_p256_key("acme"));
        held.push((ACCOUNT_KEY.to_owned(), orderer.clone(), key));
    }
    let Some(component) = declaration.components.get_mut(&EDGE) else {
        return Ok(());
    };
    for (setting, host, key) in held {
        let credential = keys
            .credentials
            .get(&host)
            .ok_or_else(|| Error::Unkeyed(host.clone()))?;
        let sealed = Setting::seal(credential.seed(), &EDGE, &setting, &key);
        seal(component, setting, host, sealed);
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

    use p256::pkcs8::DecodePrivateKey as _;
    use schema::declaration::{self, Declaration, Mode, Platform, Setting, World};
    use schema::edge::Conflict;
    use schema::kernel::Status;
    use schema::provider::bucket::BucketAccess;
    use schema::provider::dns::Kind;
    use schema::provider::machine::Ports;
    use schema::{Event as _, Hostname, Name, Retention, TopicName, native};

    use super::{ACCOUNT_KEY, certificate_key};
    use crate::fixture::*;
    use crate::*;

    #[test]
    fn each_host_is_declared_with_its_key_platform_and_system_and_each_role_names_its_hosts() {
        let fixture = Fixture::new();
        let declared = fixture.declare().expect("the fixture's declaration");
        let declaration = (declared.declaration(&fixture.keys, &[])).expect("the declaration");
        for (name, host) in &declaration.hosts {
            let evaluation = fixture
                .evaluated
                .host(&FIXTURE, name)
                .expect("an evaluated host");
            assert_eq!(host.id, fixture.keys.credentials[name].seed().id());
            assert_eq!(host.platform, evaluation.platform);
            assert_eq!(host.system, Some(evaluation.built()));
        }
        let roles = [
            &declaration.logs,
            &declaration.objects,
            &declaration.builders,
            &declaration.edges,
        ];
        let exeter = vec![EXETER];
        assert_eq!(roles, [&exeter, &exeter, &vec![ARM, EXETER, MAC], &exeter]);
        assert_eq!((declaration.locket, declaration.serial), (FIXTURE, 0));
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
        let built = |platform| Ok(BTreeMap::from([(SITE, platform)]));
        assert_eq!(apps(fixture.locket()), built(Platform::Aarch64Linux));
        fixture.host(&ARM).roles.remove(&Role::Builder);
        assert_eq!(apps(fixture.locket()), built(Platform::X86_64Linux));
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
        let name = Name::from_static("mirror");
        apps.locket().apps.insert(name.clone(), mirror);
        let flake = apps.evaluated.apps[&SITE].clone();
        apps.evaluated.apps.insert(name, flake);
        let mut modules = Fixture::new();
        let site = modules.evaluation(&ARM).serve["site.example.org"].clone();
        let served = &mut modules.evaluation(&MAC).serve;
        served.insert(Hostname::from_static("site.example.org"), site);
        let mut both = Fixture::new();
        let app = both.locket().apps.get_mut(&SITE).expect("the app");
        app.hostnames
            .push(Hostname::from_static("mail.example.org"));
        for (fixture, name) in [
            (apps, HOSTNAME),
            (modules, Hostname::from_static("site.example.org")),
            (both, Hostname::from_static("mail.example.org")),
        ] {
            assert_eq!(fixture.declare(), Err(Error::Served(Conflict::Twice(name))));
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
        let site = fixture.evaluation(&ARM).serve.get_mut("site.example.org");
        let ports = site.expect("arm's hostname");
        let forward = ports[&8443];
        ports.insert(80, forward);
        let name = Hostname::from_static("site.example.org");
        assert_eq!(
            fixture.declare(),
            Err(Error::Served(Conflict::Redirect(name)))
        );
    }

    #[test]
    fn an_app_granted_sockets_is_refused() {
        let mut fixture = Fixture::new();
        let flake = fixture.evaluated.apps.get_mut(&SITE);
        let flake = flake.expect("the app's flake");
        flake.component = Some("memory = \"1 MiB\"\n[grants]\nsockets = true\n".to_owned());
        assert_eq!(fixture.declare(), Err(Error::Sockets(SITE)));
    }

    #[test]
    fn a_served_hostname_states_no_address_record() {
        let mut fixture = Fixture::new();
        let mail = fixture
            .evaluation(&EXETER)
            .hostnames
            .get_mut("mail.example.org");
        let address = Record {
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
        fixture.host(&MAC).machine = Some(Vendored {
            vendor: vendor.clone(),
            options: Machine {
                account: Accounted::Host(EXETER),
                settings: serde_json::Map::new(),
            },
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
            (EDGE, vec![ARM, EXETER, MAC]),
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
            serve: BTreeMap::new(),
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
        fixture.host(&EXETER).objects = Some(Vendored {
            vendor: GOOGLE_CLOUD,
            options: Objects {
                account: "acme".to_owned(),
                bucket: "backup".to_owned(),
            },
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

    /// Returns the fixture with the grant of the key `account-key` to `secrets`.
    fn keyed() -> Fixture {
        let mut fixture = Fixture::new();
        let secrets = fixture.release.get_mut(&SECRETS).expect("secrets");
        secrets.component.grants.keys = vec!["account-key".to_owned()];
        fixture
    }

    #[test]
    fn a_granted_key_is_sealed_to_each_host_as_the_key_identity_signs_with_by_its_name() {
        let fixture = keyed();
        let declared = fixture.declare().expect("the fixture's declaration");
        let secrets = &declared
            .declaration(&Keys::default(), &[])
            .expect("the declaration")
            .components[&SECRETS];
        for key in &secrets.grants.keys {
            let Some(Setting::Sealed(sealed)) = secrets.settings.get(key) else {
                panic!("`{key}` is no sealed setting");
            };
            assert_eq!(
                sealed.keys().collect::<Vec<_>>(),
                secrets.hosts.iter().collect::<Vec<_>>()
            );
            for (host, bytes) in sealed {
                let seed = fixture.keys.credentials[host].seed();
                let opened = Setting::open(seed, SECRETS.as_str(), key, bytes).expect("it opens");
                let held = p256::ecdsa::SigningKey::from_pkcs8_pem(&opened).expect("a P-256 key");
                let named = seed.component(&SECRETS).named_p256_key(key);
                assert_eq!(held.verifying_key(), named.verifying_key());
            }
        }
    }

    #[test]
    fn a_key_is_not_named_as_a_stated_setting() {
        let mut fixture = keyed();
        let secrets = fixture.release.get_mut(&SECRETS).expect("secrets");
        let key = secrets.component.grants.keys[0].clone();
        secrets
            .component
            .settings
            .insert(key.clone(), "stated".to_owned());
        let settled = Error::Settled {
            component: SECRETS,
            setting: key,
        };
        assert_eq!(fixture.declare(), Err(settled));
    }

    /// Returns the fixture with the locket's seed, from which the certificates' keys derive.
    fn certified() -> (Fixture, identity::Seed<identity::Locket>) {
        let mut fixture = Fixture::new();
        fixture.keys.locket = Some(schema::test::root(0).child(&FIXTURE));
        (fixture, schema::test::root(0).child(&FIXTURE))
    }

    /// Returns the setting `setting` of `edge` in `declaration`, sealed to each host.
    fn sealed<'a>(declaration: &'a Declaration, setting: &str) -> &'a BTreeMap<Name, Vec<u8>> {
        match declaration.components[&EDGE].settings.get(setting) {
            Some(Setting::Sealed(sealed)) => sealed,
            other => panic!("`{setting}` is no sealed setting: {other:?}"),
        }
    }

    #[test]
    fn a_certificates_key_is_sealed_to_every_edge_and_the_host_that_serves_its_name() {
        let (fixture, locket) = certified();
        let declared = fixture.declare().expect("the fixture's declaration");
        let declaration = declared
            .declaration(&Keys::default(), &[])
            .expect("the declaration");
        let holders = |name: &str| {
            let setting = certificate_key(&name.parse().expect("a hostname"));
            sealed(&declaration, &setting)
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(holders("site.example.org"), [ARM, EXETER]);
        assert_eq!(holders("mail.example.org"), [EXETER]);
        assert_eq!(holders(HOSTNAME.as_str()), [EXETER]);
        let setting = certificate_key(&Hostname::from_static("site.example.org"));
        let derived = locket.named_p256_key("certificate site.example.org");
        for (host, bytes) in sealed(&declaration, &setting) {
            let seed = fixture.keys.credentials[host].seed();
            let opened = Setting::open(seed, EDGE.as_str(), &setting, bytes).expect("it opens");
            let held = p256::ecdsa::SigningKey::from_pkcs8_pem(&opened).expect("a P-256 key");
            assert_eq!(held.verifying_key(), derived.verifying_key());
            let other = fixture.keys.credentials[&MAC].seed();
            assert!(Setting::open(other, EDGE.as_str(), &setting, bytes).is_err());
        }
    }

    #[test]
    fn the_acme_accounts_key_is_sealed_to_the_orderer_alone() {
        let (fixture, locket) = certified();
        let declared = fixture.declare().expect("the fixture's declaration");
        let declaration = declared
            .declaration(&Keys::default(), &[])
            .expect("the declaration");
        let account = sealed(&declaration, ACCOUNT_KEY);
        assert_eq!(account.keys().collect::<Vec<_>>(), [&EXETER]);
        let seed = fixture.keys.credentials[&EXETER].seed();
        let opened = Setting::open(seed, EDGE.as_str(), ACCOUNT_KEY, &account[&EXETER]);
        let held = p256::ecdsa::SigningKey::from_pkcs8_pem(&opened.expect("it opens"));
        let derived = locket.named_p256_key("acme");
        assert_eq!(
            held.expect("a P-256 key").verifying_key(),
            derived.verifying_key()
        );
    }

    #[test]
    fn without_the_lockets_seed_no_certificates_key_is_sealed() {
        let declared = Fixture::new().declare().expect("the fixture's declaration");
        let declaration = declared
            .declaration(&Keys::default(), &[])
            .expect("the declaration");
        assert!(
            declaration.components[&EDGE]
                .settings
                .values()
                .all(|setting| matches!(setting, Setting::Value(_)))
        );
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
        fixture.host(&EXETER).objects = Some(Vendored {
            vendor: GOOGLE_CLOUD,
            options: Objects {
                account: "acme".to_owned(),
                bucket: "objects".to_owned(),
            },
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
        let stated = Definition {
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
            [&CLOUDFLARE, &deployer, &EDGE, &GOOGLE_CLOUD]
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
            fixture.host(&host).machine = Some(Vendored {
                vendor: GOOGLE_CLOUD,
                options: Machine {
                    account: Accounted::Account("acme".to_owned()),
                    settings: serde_json::Map::new(),
                },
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
    fn the_edge_runs_on_every_host() {
        let declared = Fixture::new().declare().expect("the fixture's declaration");
        assert_eq!(
            declared
                .declaration(&Keys::default(), &[])
                .expect("the declaration")
                .components[&EDGE]
                .hosts,
            [ARM, EXETER, MAC]
        );
    }
}
