//! The declaration computed from the files, nix's evaluation and the root key; the resources each
//! provider must provide; and the components the operator's kernel runs.

use std::collections::{BTreeMap, BTreeSet};

use identity::{NIX_CACHE, Root, Seed};
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use schema::certificate::Certificate;
use schema::declaration::{self, Declaration, Item, Mode, Platform};
use schema::edge::{self, Table};
use schema::interface::{self, nix::CACHE};
use schema::nix::Switch;
use schema::nix::narinfo::CacheKey;
use schema::provider::dns::Kind;
use schema::provider::{bucket, machine};
use schema::secrets::ITEM;
use schema::{
    Event as _, Hostname, Interface, Name, OPERATOR, Retention, Site, TopicName, native, setting,
};
use zeroize::Zeroizing;

use crate::files::filed;
use crate::secrets::{self, Note, Placed};
use crate::{
    Account, Class, Definition, Error, Evaluation, Locket, Manifest, Need, Place, Printed, Refusal,
    Role, Runs, SecretFile, Vendored, accounts,
};

/// The declaration without the buckets' access, with the machines and buckets each vendor must
/// provide, the credentials of those machines' hosts, and the notes about the files for a person
/// to read.
/// [`declaration`](Declared::declaration) completes it with the access the buckets' providers
/// return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The declaration, without the buckets' access.
    declaration: Declaration,
    /// The machines each account's provider must provide.
    pub machines: BTreeMap<Account, Vec<machine::Machine>>,
    /// The credential of each host whose machine a provider creates, which the apply that
    /// creates the machine carries ([`machine::Provision`]).
    pub credentials: BTreeMap<Name, Zeroizing<Vec<u8>>>,
    /// The buckets each account's provider must provide.
    pub buckets: BTreeMap<Account, Vec<bucket::Bucket>>,
    /// The notes about the files for a person to read.
    pub notes: Vec<Note>,
    /// The sealed files of each host that reads any, without the buckets' access, by host, with
    /// the component that places them.
    secrets: BTreeMap<Name, Placed>,
    /// Each writer of a bucket of [`buckets`](Declared::buckets), by its tokens' subject.
    writers: BTreeMap<String, Writer>,
    /// The path below its host's secrets directory of each host's bucket, by host and bucket,
    /// where the bucket's access is placed.
    paths: BTreeMap<(Name, String), String>,
}

/// A component on a host that writes a bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Writer {
    /// The host.
    host: Name,
    /// The component.
    component: Name,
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

/// Returns the platforms that `locket`'s builders build.
fn platforms(locket: &Locket) -> BTreeSet<Platform> {
    let builders = locket.with(Role::Builder);
    (builders.flat_map(|name| &locket.hosts[name].builds))
        .copied()
        .collect()
}

/// Returns the components that the operator's kernel runs, each at the operator's site. These
/// are each component of `release` that lists `command`, and each that lists `account` if
/// `locket` configures an account of the vendor it is named after; the declaration lists each
/// of them there too. A component receives its vendor's token from `tokens` as its setting
/// `token`, which no declaration contains.
///
/// # Errors
///
/// Returns [`Error::Settled`] for a setting that the kernel provides, and the errors of
/// [`Definition::grants`].
pub fn command(
    locket: &Locket,
    release: &BTreeMap<Name, Definition>,
    tokens: &BTreeMap<Name, String>,
) -> Result<BTreeMap<Name, declaration::Component>, Error> {
    let mut command = BTreeMap::new();
    for (name, definition) in release {
        if !commands(locket, name, definition) {
            continue;
        }
        let mut values = definition.component.settings.clone();
        if let Some(token) = tokens.get(name) {
            values.insert(setting::TOKEN.to_owned(), token.clone());
        }
        let source = declaration::Source::Release;
        let component = component(name, definition, source, (Vec::new(), true), values)?;
        command.insert(name.clone(), component);
    }
    Ok(command)
}

/// Returns whether the component `name` of the release, defined by `definition`, runs in the
/// operator's kernel. It does if it lists `command`, or if it lists `account` and `locket`
/// configures an account for it.
fn commands(locket: &Locket, name: &Name, definition: &Definition) -> bool {
    let runs = &definition.component.runs;
    runs.lists(Place::Command)
        || (runs.lists(Place::Account)
            && (locket.accounts.get(name)).is_some_and(|accounts| !accounts.is_empty()))
}

/// Returns the evaluation in `printed` of each host of `locket`, keyed by the host's name. A
/// host missing from `printed` is omitted.
pub(crate) fn evaluations<'a>(
    locket: &'a Locket,
    printed: &'a Printed,
) -> BTreeMap<&'a Name, &'a Evaluation> {
    let hosts = locket.hosts.keys();
    hosts
        .filter_map(|name| Some((name, printed.host(&locket.name, name)?)))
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
        .map(|(component, definition)| {
            let runs = &definition.component.runs;
            let hosts = locket.hosts.iter().filter(|(_, host)| {
                runs.lists(Place::Class(Class::from(host.platform)))
                    || host.roles.iter().any(|&role| runs.lists(Place::Role(role)))
            });
            let hosts = hosts.map(|(name, _)| name.clone()).collect();
            (component.clone(), hosts)
        })
        .collect()
}

impl Manifest<'_> {
    /// Returns the declaration of the locket `locket` of `files`, computed with `release` (the
    /// definition of each component of locket's release), `printed` (nix's output for the hosts),
    /// `apps` (the apps as nix built them), the root key `root` and `opened` (the value of each
    /// sealed file). Also returns the machines each vendor must provide, the credential of each
    /// of their hosts, and the notes about the files. The declaration's serial is 0; the command
    /// replaces it with the serial after the running declaration's, which it learns from the hosts.
    ///
    /// Every key is derived from `root` by name: each host's credential, which a provider writes
    /// into the machine it creates, and each item sealed to a host. Each sealed file a host reads
    /// ([`secrets`](Manifest::secrets)) whose value `opened` contains, and the credential of each
    /// guest of a Mac, is placed by the component that places the host's sealed files
    /// (`placer`); [`declaration`](Declared::declaration) seals them to it.
    ///
    /// Each host is declared with its system from `printed`, as a store path and the derivation
    /// that builds it. A host missing from `printed` runs its image, serves no hostname, and reads
    /// no sealed file. A component of the release runs on each host that its `runs` places it on,
    /// and at the operator's site if the command runs it ([`command`]). An app runs from its
    /// build's output where the locket's file places it. Each native component runs on every host
    /// and at the operator's site. A host's `locket.serve` is its
    /// [`serve`](declaration::Host::serve), which the edges serve. The key of each served
    /// hostname's certificate is sealed to its holders, and the ACME account's to the orderer, as
    /// items of `edge` (`certify`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::ReservedHost`] for a host named [`OPERATOR`], [`Error::Databases`] unless
    /// exactly one host has the role `database`, [`Error::Unbuildable`] for a host whose platform
    /// has no builder, [`Error::Reserved`] for an app with the name of a component of locket,
    /// [`Error::Runs`] for an app whose `component.toml` sets `runs`, [`Error::Refused`] for an
    /// app granted `unsafe`, `sockets` or a write to one of locket's topics, or importing one of
    /// locket's interfaces but the database and identity, the errors of [`Definition::grants`],
    /// the errors of `networks` for the served hostnames,
    /// [`Error::Served`] for hostnames that form no port table ([`Table::of`]),
    /// [`Error::DefinedTwice`] for a topic defined twice, [`Error::Settled`] for a setting that
    /// locket provides, the errors of [`secrets`](Manifest::secrets), of `hosts` and of `buckets`,
    /// and the errors of `routed`.
    pub fn declare(
        &self,
        root: &Seed<Root>,
        opened: &BTreeMap<SecretFile, Zeroizing<Vec<u8>>>,
    ) -> Result<Declared, Error> {
        let Manifest {
            locket,
            release,
            printed,
            apps,
            ..
        } = *self;
        if let Some(name) = locket.hosts.keys().find(|name| **name == OPERATOR) {
            return Err(Error::ReservedHost(name.clone()));
        }
        let databases: Vec<Name> = locket.with(Role::Database).cloned().collect();
        let [database] = <[Name; 1]>::try_from(databases).map_err(Error::Databases)?;
        let builders = platforms(locket);
        if let Some((name, _)) =
            (locket.hosts.iter()).find(|(_, host)| !builders.contains(&host.platform))
        {
            return Err(Error::Unbuildable(name.clone()));
        }
        let evaluations = evaluations(locket, printed);
        let (secrets, mut notes) = self.secrets()?;
        let seed = root.child(&locket.name);
        let mut placed = secrets::placed(&secrets, opened, &seed);
        networks(locket, &evaluations)?;
        let placements = placements(locket, release);
        let mut topics: BTreeMap<TopicName, Retention> = schema::retention().into_iter().collect();
        let mut produce = |produced: &BTreeMap<TopicName, Retention>| -> Result<(), Error> {
            for (topic, &keep) in produced {
                if topics.insert(topic.clone(), keep).is_some() {
                    return Err(Error::DefinedTwice(topic.clone()));
                }
            }
            Ok(())
        };
        let mut components = BTreeMap::new();
        for (name, definition) in release {
            let hosts = &placements[name];
            let operator = commands(locket, name, definition);
            if hosts.is_empty() && !operator {
                continue;
            }
            produce(&definition.component.topics)?;
            let values = definition.component.settings.clone();
            let source = declaration::Source::Release;
            let placed = (hosts.clone(), operator);
            let component = component(name, definition, source, placed, values)?;
            components.insert(name.clone(), component);
        }
        let natives = native::components(&[]);
        for (name, app) in &locket.apps {
            if release.contains_key(name) || natives.contains_key(name) {
                return Err(Error::Reserved(name.clone()));
            }
            let Some(flake) = apps.get(name) else {
                continue;
            };
            let definition = &flake.definition;
            if definition.component.runs != Runs::Placed {
                return Err(Error::Runs(name.clone()));
            }
            if let Some(grant) = refusal(definition) {
                return Err(Error::Refused {
                    component: name.clone(),
                    grant,
                });
            }
            produce(&definition.component.topics)?;
            let source = declaration::Source::Store(flake.built.clone());
            let values = definition.component.settings.clone();
            let placed = (app.hosts.clone(), false);
            let mut component = component(name, definition, source, placed, values)?;
            component.hostnames = app.hostnames.clone();
            components.insert(name.clone(), component);
        }
        let every: Vec<Name> = locket.hosts.keys().cloned().collect();
        components.extend(native::components(&every));
        let providers = Providers {
            locket,
            release,
            placements: &placements,
            accounts: accounts(locket),
        };
        let Hosts {
            declared: hosts,
            machines,
            credentials,
        } = hosts(root, &providers, &evaluations, &mut placed)?;
        let (buckets, writers, paths) = buckets(&providers, &evaluations, &seed, &database)?;
        let mut declaration = Declaration {
            locket: locket.name.clone(),
            serial: 0,
            hosts,
            replicas: (locket.with(Role::Replica))
                .filter(|host| **host != database)
                .cloned()
                .collect(),
            database,
            bucket: None,
            builders: (locket.with(Role::Builder))
                .map(|name| {
                    Ok(declaration::Builder {
                        host: name.clone(),
                        platforms: locket.hosts[name].builds.clone(),
                        key: cache_key(&seed, locket, &components, name)?,
                    })
                })
                .collect::<Result<_, Error>>()?,
            operator_key: CacheKey::of(format!("{}-{OPERATOR}", locket.name), &copier(&seed)),
            edges: locket.with(Role::Edge).cloned().collect(),
            components,
            topics,
        };
        let table = Table::of(&declaration)?;
        certify(&mut declaration, &table, &seed, (release, &placements));
        routed(&declaration)?;
        notes.sort();
        Ok(Declared {
            declaration,
            machines,
            credentials,
            buckets,
            notes,
            secrets: placed,
            writers,
            paths,
        })
    }
}

/// Returns the secret of the key with which the command signs each store object it adds to a
/// builder's store through `locket:nix/copy`: the key that `kernel`, the command, derives at the
/// operator's site for [`NIX_CACHE`]. The declaration names its public half
/// (`Declaration::operator_key`).
pub fn copier(seed: &Seed<identity::Locket>) -> Zeroizing<[u8; 32]> {
    let site = seed.child(&OPERATOR);
    site.component(&native::KERNEL).named_ed25519_key(NIX_CACHE)
}

/// Returns the hostnames that the modules of the hosts `evaluations` describes serve on a port.
fn modules<'a>(evaluations: &BTreeMap<&'a Name, &'a Evaluation>) -> Vec<&'a Hostname> {
    let serve = evaluations
        .values()
        .flat_map(|evaluation| evaluation.serve.iter());
    let served = serve.filter(|(_, ports)| !ports.is_empty());
    served.map(|(name, _)| name).collect()
}

/// Returns the hostnames that the edges serve: each app's, and each that a module serves on a
/// port.
pub(crate) fn served<'a>(
    locket: &'a Locket,
    evaluations: &BTreeMap<&'a Name, &'a Evaluation>,
) -> BTreeSet<&'a Hostname> {
    let apps = locket.apps.values().flat_map(|app| app.hostnames.iter());
    apps.chain(modules(evaluations)).collect()
}

/// Returns the key of the cache of the builder `host`: the public half of the key that the one
/// component of `components` exporting `locket:nix/cache` on `host` derives for
/// [`NIX_CACHE`], named `<locket>-<host>`.
///
/// # Errors
///
/// Returns [`Error::Uncached`] unless exactly one component on `host` exports
/// `locket:nix/cache` ([`declaration::exporter`]).
fn cache_key(
    seed: &Seed<identity::Locket>,
    locket: &Locket,
    components: &BTreeMap<Name, declaration::Component>,
    host: &Name,
) -> Result<CacheKey, Error> {
    let name =
        declaration::exporter(components, host, &CACHE).map_err(|source| Error::Uncached {
            host: host.clone(),
            source: Box::new(source),
        })?;
    let nix = seed.child(host).component(name);
    let secret = nix.named_ed25519_key(NIX_CACHE);
    Ok(CacheKey::of(format!("{}-{host}", locket.name), &secret))
}

/// The providers of a locket's vendors, which create its machines and buckets: the components of
/// `release` that the operator's kernel or a host runs, and the accounts the locket configures.
struct Providers<'a> {
    locket: &'a Locket,
    release: &'a BTreeMap<Name, Definition>,
    placements: &'a BTreeMap<Name, Vec<Name>>,
    accounts: BTreeSet<Account>,
}

impl Providers<'_> {
    /// Returns the account `account` of `vendor`, whose provider creates `need` of `host`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unprovided`] if no component provides `vendor`: none is named after it,
    /// or it runs nowhere, as where the locket configures no account of `vendor`; and
    /// [`Error::Unaccounted`] if `vendor` has no account `account`.
    fn account(
        &self,
        host: &Name,
        need: Need,
        vendor: &Name,
        account: &str,
    ) -> Result<Account, Error> {
        let commanded = (self.release.get(vendor))
            .is_some_and(|definition| commands(self.locket, vendor, definition));
        let placed = (self.placements.get(vendor)).is_some_and(|hosts| !hosts.is_empty());
        if !commanded && !placed {
            return Err(Error::Unprovided {
                host: host.clone(),
                vendor: vendor.clone(),
                need,
            });
        }
        let filed = filed(&self.accounts, vendor, account).cloned();
        filed.ok_or_else(|| Error::Unaccounted {
            host: host.clone(),
            vendor: vendor.clone(),
            account: account.to_owned(),
        })
    }
}

/// The hosts of a declaration, and what providers create for them.
struct Hosts {
    /// Each host, as the declaration lists it.
    declared: BTreeMap<Name, declaration::Host>,
    /// The machines each account's provider creates.
    machines: BTreeMap<Account, Vec<machine::Machine>>,
    /// The credential of each host whose machine a provider creates.
    credentials: BTreeMap<Name, Zeroizing<Vec<u8>>>,
}

/// Returns each host of the providers' locket as the declaration lists it, as `evaluations`
/// describes it, with the machines its providers create and their hosts' credentials, derived
/// from `root`. The credential of each guest is added to its Mac's sealed files in `placed`, at
/// the path the Mac's evaluation names, which the component that switches the Mac places.
///
/// # Errors
///
/// Returns [`Error::Guested`] for a guest that also has a provider's machine,
/// [`Error::Imageless`] for a provider's machine of a host that is not NixOS, which has no image,
/// [`Error::Unhosted`] for a guest whose host is no Mac of the locket, [`Error::Unswitched`] for
/// a Mac with a guest that does not run exactly one component that switches it,
/// [`Error::Uncredentialed`] for a guest whose credential's path the Mac's evaluation does not
/// name, and the errors of [`Providers::account`] for a provider's machine.
fn hosts(
    root: &Seed<Root>,
    providers: &Providers<'_>,
    evaluations: &BTreeMap<&Name, &Evaluation>,
    placed: &mut BTreeMap<Name, Placed>,
) -> Result<Hosts, Error> {
    let locket = providers.locket;
    let seed = root.child(&locket.name);
    let mut hosts = Hosts {
        declared: BTreeMap::new(),
        machines: BTreeMap::new(),
        credentials: BTreeMap::new(),
    };
    for (name, host) in &locket.hosts {
        let evaluation = evaluations.get(name);
        if let Some(guest) = &host.guest {
            if host.machine.is_some() {
                return Err(Error::Guested(name.clone()));
            }
            let mac = locket.mac(name, guest)?;
            let unswitched = || Error::Unswitched {
                host: mac.clone(),
                need: Need::Guest(name.clone()),
            };
            let release = providers.release;
            let component = placer(release, providers.placements, &Switch::TOPIC, mac)
                .ok_or_else(unswitched)?;
            let placed =
                (placed.entry(mac.clone())).or_insert_with(|| Placed::new(component.clone()));
            let credential = locket.credential(root, name).to_bytes();
            let path = (evaluations.get(mac)).and_then(|mac| mac.credentials.get(name));
            let uncredentialed = || Error::Uncredentialed {
                mac: mac.clone(),
                guest: name.clone(),
            };
            let path = path.ok_or_else(uncredentialed)?;
            placed
                .secrets
                .files
                .insert(path.clone(), credential.to_vec());
        }
        let mut machine = None;
        if let Some(Vendored { vendor, options }) = &host.machine {
            if Class::from(host.platform) != Class::Nixos {
                return Err(Error::Imageless(name.clone()));
            }
            let account = providers.account(name, Need::Machine, vendor, &options.account)?;
            // For an edge, the vendor's firewall admits the same ports as the edge's own firewall.
            // For any other host, it admits nothing.
            let ports = match evaluation {
                Some(evaluation) if host.roles.contains(&Role::Edge) => evaluation.firewall.clone(),
                _ => machine::Ports {
                    tcp: Vec::new(),
                    udp: Vec::new(),
                },
            };
            let settings = serde_json::Value::Object(options.settings.clone()).to_string();
            machine = Some(declaration::Machine {
                provider: vendor.clone(),
                account: account.name.clone(),
                settings: settings.clone(),
            });
            let machines = hosts.machines.entry(account).or_default();
            machines.push(machine::Machine {
                host: name.to_string(),
                platform: host.platform,
                settings,
                ports,
            });
            let credential = locket.credential(root, name).to_bytes();
            hosts.credentials.insert(name.clone(), credential);
        }
        let declared = declaration::Host {
            id: seed.child(name).id(),
            platform: host.platform,
            system: evaluation.map(|evaluation| evaluation.built()),
            machine,
            serve: evaluation
                .map(|evaluation| evaluation.serve.clone())
                .unwrap_or_default(),
            egress: evaluation
                .map(|evaluation| evaluation.egress.clone())
                .unwrap_or_default(),
        };
        hosts.declared.insert(name.clone(), declared);
    }
    Ok(hosts)
}

/// The buckets each account's provider must provide, each of their writers by its tokens'
/// subject, and the path below its host's secrets directory of each host's bucket, by host and
/// bucket.
type Buckets = (
    BTreeMap<Account, Vec<bucket::Bucket>>,
    BTreeMap<String, Writer>,
    BTreeMap<(Name, String), String>,
);

/// Returns each bucket that the hosts of the providers' locket write, keyed by its vendor and
/// its account, and each of its writers by its tokens' subject: each bucket in a host's
/// `locket.buckets`, written by the component on the host that places sealed files (`placer`);
/// and the locket's bucket, written by `database` on `database`, the database's host, and on each
/// host of the role `replica`. Each bucket names each writer with the JWK of its P-256 key, and
/// the issuer of their tokens, which is the locket's relay as computed by [`identity::issuer`].
/// A host's bucket's access is placed at the path its evaluation names.
///
/// # Errors
///
/// Returns the errors of [`Providers::account`] for each bucket, [`Error::Unswitched`] for a
/// host that has buckets but does not run exactly one component that switches it, and
/// [`Error::Unissued`] if a host writes to a bucket and the locket declares no relay.
fn buckets(
    providers: &Providers<'_>,
    evaluations: &BTreeMap<&Name, &Evaluation>,
    seed: &Seed<identity::Locket>,
    database: &Name,
) -> Result<Buckets, Error> {
    let Providers {
        locket,
        release,
        placements,
        ..
    } = *providers;
    let relay = locket.relay_url().as_ref().map(identity::issuer);
    let issuer = |host: &Name| relay.clone().ok_or_else(|| Error::Unissued(host.clone()));
    let mut writers = BTreeMap::new();
    let mut writer = |host: &Name, component: &Name| {
        let placement = schema::Placement {
            component: component.clone(),
            site: Site::Host(host.clone()),
        };
        let subject = schema::Principal::Component(placement).to_string();
        let key = seed.child(host).component(component).p256_key();
        let typed = Writer {
            host: host.clone(),
            component: component.clone(),
        };
        writers.insert(subject.clone(), typed);
        bucket::Writer {
            subject,
            key: identity::jwk(&key),
        }
    };
    let mut buckets: BTreeMap<Account, Vec<bucket::Bucket>> = BTreeMap::new();
    let mut paths = BTreeMap::new();
    for name in locket.hosts.keys() {
        let Some(configured) = evaluations.get(name).map(|evaluation| &evaluation.buckets) else {
            continue;
        };
        for (bucket, options) in configured {
            let need = || Need::Bucket(bucket.clone());
            let unswitched = || Error::Unswitched {
                host: name.clone(),
                need: need(),
            };
            let placer =
                placer(release, placements, &Switch::TOPIC, name).ok_or_else(unswitched)?;
            let account = providers.account(name, need(), &options.vendor, &options.account)?;
            buckets.entry(account).or_default().push(bucket::Bucket {
                host: Some(bucket::BucketHost {
                    name: name.to_string(),
                    directory: options.directory.clone(),
                }),
                name: bucket.clone(),
                writers: vec![writer(name, placer)],
                issuer: issuer(name)?,
            });
            paths.insert((name.clone(), bucket.clone()), options.path.clone());
        }
    }
    if let Some(bucket) = &locket.bucket {
        let need = Need::Bucket(bucket.options.bucket.clone());
        let options = &bucket.options;
        let account = providers.account(database, need, &bucket.vendor, &options.account)?;
        let members = [database].into_iter().chain(locket.with(Role::Replica));
        let members: BTreeSet<&Name> = members.collect();
        let written = members
            .into_iter()
            .map(|host| writer(host, &native::DATABASE));
        buckets.entry(account).or_default().push(bucket::Bucket {
            host: None,
            name: options.bucket.clone(),
            writers: written.collect(),
            issuer: issuer(database)?,
        });
    }
    Ok((buckets, writers, paths))
}

/// Returns the component of `release` that `placements` places on `host` whose grant writes
/// `topic`, or `None` unless exactly one does. The one that writes `locket.switch`, the topic of
/// [`Switch`], activates the host and places its sealed files (`nixos` on NixOS, `nix-darwin` on
/// a Mac); the one that writes `locket.certificate`, the topic of [`Certificate`], holds the
/// host's certificates' keys (`edge`).
pub(crate) fn placer<'a>(
    release: &'a BTreeMap<Name, Definition>,
    placements: &BTreeMap<Name, Vec<Name>>,
    topic: &TopicName,
    host: &Name,
) -> Option<&'a Name> {
    let placers: Vec<&Name> = (release.iter())
        .filter(|(name, definition)| {
            let placed = placements
                .get(*name)
                .is_some_and(|hosts| hosts.contains(host));
            placed && definition.component.grants.uses(topic, Mode::Write)
        })
        .map(|(name, _)| name)
        .collect();
    match placers[..] {
        [placer] => Some(placer),
        _ => None,
    }
}

impl Declared {
    /// Returns the names of the declaration's hosts.
    pub fn hosts(&self) -> impl Iterator<Item = &Name> {
        self.declaration.hosts.keys()
    }

    /// Returns the declaration with `accessed`, the access that the buckets' providers returned
    /// for each bucket's writer, and each host's sealed files sealed under the root key `root`.
    /// The locket's bucket becomes the declaration's [`bucket`](Declaration::bucket), with the
    /// audience of each of its writers' hosts, and its authorities `database`'s `http` grant
    /// ([`declaration::Bucket::authorities`]). Every other bucket becomes files of its host,
    /// placed by its writer in the directory the host's evaluation names: `url`, `environment`
    /// with one `KEY=value` line per variable, each file the vendor names, and the token file
    /// `token` for the writer's audience. The files of each host are one item,
    /// [`ITEM`](schema::secrets::ITEM), of the component that places them, sealed to the host.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnknownBucket`] for an access to a bucket that
    /// [`buckets`](Declared::buckets) does not list, or for a writer it does not list.
    ///
    /// # Panics
    ///
    /// Panics if the component that places a host's sealed files, or `database`, is not in the
    /// declaration, which [`declare`](Manifest::declare) rules out: it chose that component
    /// among the declaration's, and it lists each native component.
    pub fn declaration(
        &self,
        root: &Seed<Root>,
        accessed: &[bucket::BucketAccess],
    ) -> Result<Declaration, Error> {
        let mut declaration = self.declaration.clone();
        let mut placed = self.secrets.clone();
        let seed = root.child(&declaration.locket);
        let listed = self.buckets.values().flatten();
        for access in accessed {
            let unknown = || Error::UnknownBucket {
                host: access.host.clone(),
                bucket: access.name.clone(),
            };
            let bucket = (listed.clone()).find(|bucket| {
                let host = bucket.host.as_ref().map(|host| &host.name);
                host == access.host.as_ref() && bucket.name == access.name
            });
            let written = bucket.is_some_and(|bucket| {
                let mut writers = bucket.writers.iter();
                writers.any(|writer| writer.subject == access.writer)
            });
            let writer = self.writers.get(&access.writer).filter(|_| written);
            let Writer { host, component } = writer.ok_or_else(unknown)?;
            if access.host.is_none() {
                let bucket = declaration
                    .bucket
                    .get_or_insert_with(|| declaration::Bucket {
                        url: access.url.clone(),
                        audiences: BTreeMap::new(),
                    });
                (bucket.audiences).insert(host.clone(), access.audience.clone());
                continue;
            }
            let secrets = &mut placed
                .entry(host.clone())
                .or_insert_with(|| Placed::new(component.clone()))
                .secrets;
            let path = self.paths.get(&(host.clone(), access.name.clone()));
            let directory = path.ok_or_else(unknown)?;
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
                (secrets.files).insert(format!("{directory}/{file}"), value.into_bytes());
            }
            let token = format!("{directory}/token");
            secrets.tokens.insert(token, access.audience.clone());
        }
        if let Some(bucket) = &declaration.bucket {
            let database = declaration.components.get_mut(&native::DATABASE);
            let database = database.expect("every declaration lists `database`");
            database.instance.grants.http = bucket.authorities();
        }
        for (host, Placed { component, secrets }) in placed {
            let value = Zeroizing::new(schema::encode(&secrets));
            let sealed = Item::seal(&seed.child(&host), &component, ITEM, &value);
            let placer = declaration.components.get_mut(&component);
            let placer = placer.expect("the placer of a host's sealed files is declared");
            seal(placer, ITEM.to_owned(), host, sealed);
        }
        Ok(declaration)
    }
}

/// Adds `sealed`, sealed to `host`, to the item `item` of `component`.
fn seal(component: &mut declaration::Component, item: String, host: Name, sealed: Vec<u8>) {
    let hosts = &mut component.sealed.entry(item).or_default().0;
    hosts.insert(host, sealed);
}

/// The interfaces of locket that an app may import, besides those the kernel serves under a
/// grant: the database, and the identity of its caller.
const OPEN: [Interface; 5] = [
    interface::database::READ,
    interface::database::WRITE,
    interface::key::DERIVE,
    interface::key::OPEN,
    interface::key::TOKEN,
];

/// Returns what the files refuse the app that `definition` defines: the grants `unsafe` and
/// `sockets`, which no app has; an import of `wasi:http/handler`, which the kernel links for no
/// component; an import of one of locket's interfaces but [`OPEN`]'s, which release components
/// export to each other and to the operator; an export of any of locket's interfaces, whose
/// requests are the release's and the operator's; and a grant to write one of locket's topics,
/// which only locket's components and the operator write.
fn refusal(definition: &Definition) -> Option<Refusal> {
    let grants = &definition.component.grants;
    if grants.r#unsafe {
        return Some(Refusal::Unsafe);
    }
    if grants.sockets {
        return Some(Refusal::Sockets);
    }
    let imports = &definition.world.imports;
    if (imports.iter()).any(|import| import.eq_ignore_version(&interface::http::HANDLER)) {
        return Some(Refusal::Handler);
    }
    let internal = |import: &&Interface| {
        import.namespace() == "locket" && !OPEN.iter().any(|open| open.eq_ignore_version(import))
    };
    if let Some(import) = imports.iter().find(internal) {
        return Some(Refusal::Import(import.clone()));
    }
    let lockets = |export: &&Interface| export.namespace() == "locket";
    if let Some(export) = definition.world.exports.iter().find(lockets) {
        return Some(Refusal::Export(export.clone()));
    }
    let lockets = |(topic, how): (&TopicName, &Mode)| {
        (*how == Mode::Write && topic.namespace() == "locket").then(|| topic.clone())
    };
    grants.topics.iter().find_map(lockets).map(Refusal::Write)
}

/// Returns the component `name`, defined by `definition`, run from `source` on the hosts of
/// `placed` and, if it says so, at the operator's site, with the settings `values` and no item.
///
/// # Errors
///
/// Returns [`Error::Settled`] for a setting that the kernel provides, and the errors of
/// [`Definition::grants`].
fn component(
    name: &Name,
    definition: &Definition,
    source: declaration::Source,
    (hosts, operator): (Vec<Name>, bool),
    values: BTreeMap<String, String>,
) -> Result<declaration::Component, Error> {
    if let Some(setting) = values.keys().find(|setting| setting::is_kernels(setting)) {
        return Err(Error::Settled {
            component: name.clone(),
            setting: setting.clone(),
        });
    }
    let grants = definition.grants(name)?;
    Ok(declaration::Component {
        instance: declaration::Instance {
            source,
            world: definition.world.clone(),
            settings: values,
            grants,
            memory: Some(definition.component.memory),
        },
        hosts,
        operator,
        hostnames: Vec::new(),
        sealed: BTreeMap::new(),
    })
}

/// Returns the host that serves the locket's relay, with the hosts as `evaluations` describes
/// them: the host whose modules serve the relay's name, which lib.nix's `relayerOf` chooses as the
/// first edge that runs NixOS, by name, when it evaluates the hosts. `None` for a locket with no
/// relay, or none that a host serves.
pub(crate) fn relayer<'a>(
    locket: &Locket,
    evaluations: &BTreeMap<&'a Name, &'a Evaluation>,
) -> Option<&'a Name> {
    let relay = locket.relay.as_ref()?;
    let serves =
        |(_, evaluation): &(&&'a Name, &&'a Evaluation)| evaluation.serve.contains_key(relay);
    evaluations.iter().find(serves).map(|(host, _)| *host)
}

/// Checks what the locket's hosts serve and reach, with the hosts as `evaluations` describes
/// them: an edge serves each hostname that the apps and the modules serve, and a host serves the
/// relay ([`relayer`]); a unit of a host's `locket.egress` reaches the internet through an edge;
/// and no module declares an address record for a served hostname.
/// That each hostname is served once, and how, is the port table's to check ([`Table::of`]).
///
/// # Errors
///
/// Returns [`Error::Edgeless`] for a module's hostname and [`Error::Unproxied`] for a unit of a
/// host's `locket.egress` if no host is an edge, [`Error::Unrelayed`] for the locket's relay if
/// no host serves it, and [`Error::Addressed`] for an `A` or `AAAA` record that a module declares
/// for a served hostname.
fn networks(locket: &Locket, evaluations: &BTreeMap<&Name, &Evaluation>) -> Result<(), Error> {
    if locket.with(Role::Edge).next().is_none() {
        if let Some(name) = modules(evaluations).first() {
            return Err(Error::Edgeless((*name).clone()));
        }
        let mut units = (evaluations.iter())
            .flat_map(|(host, evaluation)| evaluation.egress.keys().map(move |unit| (host, unit)));
        if let Some((host, unit)) = units.next() {
            return Err(Error::Unproxied {
                host: (*host).clone(),
                unit: unit.clone(),
            });
        }
    }
    if let Some(relay) = &locket.relay
        && relayer(locket, evaluations).is_none()
    {
        return Err(Error::Unrelayed(relay.clone()));
    }
    let served = served(locket, evaluations);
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

/// Seals the key of the certificate of each hostname of `table` to each of its
/// [`holders`](edge::holders), as the item [`edge::certificate_key`], and the ACME account's key to
/// the [`orderer`](edge::orderer), as the item [`edge::ACCOUNT_KEY`]. Each is sealed to the host's
/// [`placer`] of `locket.certificate` among `release` as `placements` places it, and a host with no
/// such component is sealed no key. Each key is derived from the locket's key by its name,
/// `certificate <hostname>` or `acme`, and is encoded as PKCS #8 in PEM.
fn certify(
    declaration: &mut Declaration,
    table: &Table,
    locket: &Seed<identity::Locket>,
    (release, placements): (&BTreeMap<Name, Definition>, &BTreeMap<Name, Vec<Name>>),
) {
    let pem = |key: p256::ecdsa::SigningKey| {
        let pem = key.to_pkcs8_pem(LineEnding::LF);
        pem.expect("a P-256 key encodes as PKCS #8").to_string()
    };
    let mut keys = Vec::new();
    for name in table.names() {
        let key = pem(locket.named_p256_key(&format!("certificate {name}")));
        for host in edge::holders(declaration, name) {
            keys.push((edge::certificate_key(name), host.clone(), key.clone()));
        }
    }
    if let Some(orderer) = edge::orderer(declaration) {
        let key = pem(locket.named_p256_key("acme"));
        keys.push((edge::ACCOUNT_KEY.to_owned(), orderer.clone(), key));
    }
    for (item, host, key) in keys {
        let Some(name) = placer(release, placements, &Certificate::TOPIC, &host) else {
            continue;
        };
        let component = declaration.components.get_mut(name);
        let component = component.expect("a component placed on a host is declared");
        let sealed = Item::seal(&locket.child(&host), name, &item, key.as_bytes());
        seal(component, item, host, sealed);
    }
}

/// Checks that each component of `declaration` is placed, routed and granted in a way the kernel
/// can apply. A WebAssembly component's import of a package's interface is routed to the single
/// component that exports it. The kernel serves every other `wasi:` interface, and a native
/// component may have no exporter to send to.
///
/// # Errors
///
/// [`Error::UnknownHost`] for a component on a host that the declaration does not contain,
/// [`Error::Unrouted`] for an import that is not exported by exactly one component, and
/// [`Error::UnknownTopic`] for a grant of a topic that the declaration does not contain.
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
        let routed = |interface: &&Interface| {
            interface.namespace() == "wasi"
                || declaration::route(&declaration.components, name, interface).is_some()
        };
        let instance = &component.instance;
        if instance.source != declaration::Source::Native
            && let Some(interface) = instance.world.imports.iter().find(|i| !routed(i))
        {
            return Err(Error::Unrouted {
                component: name.clone(),
                interface: interface.clone(),
            });
        }
        let grants = &instance.grants;
        if let Some(topic) =
            (grants.topics.keys()).find(|topic| !declaration.topics.contains_key(*topic))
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
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};

    use identity::Credential;
    use p256::pkcs8::DecodePrivateKey as _;
    use schema::declaration::{self, Declaration, Envelope, Item, Mode, Platform, World};
    use schema::edge::{self, ACCOUNT_KEY, Conflict, Table, certificate_key};
    use schema::interface;
    use schema::kernel::Status;
    use schema::provider::bucket::{self, BucketAccess};
    use schema::provider::dns::Kind;
    use schema::provider::machine::Ports;
    use schema::secrets::{ITEM, Secrets};
    use schema::{Event as _, Hostname, Interface, Name, OPERATOR, Retention, TopicName, native};

    use proptest::collection::{btree_set, vec};
    use proptest::prelude::*;
    use proptest::sample::select;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn each_host_is_declared_with_its_key_platform_and_system_and_each_role_names_its_hosts() {
        let fixture = Fixture::new();
        let declaration = fixture.declaration();
        for (name, host) in &declaration.hosts {
            let evaluation = fixture
                .printed
                .host(&FIXTURE, name)
                .expect("an evaluated host");
            assert_eq!(host.id, fixture.seed(name).id());
            assert_eq!(host.platform, evaluation.platform);
            assert_eq!(host.system, Some(evaluation.built()));
        }
        let roles = [&declaration.replicas, &declaration.edges];
        let exeter = vec![EXETER];
        assert_eq!(declaration.database, EXETER);
        assert_eq!(roles, [&vec![], &exeter]);
        let builders: Vec<(&Name, Vec<Platform>)> = (declaration.builders.iter())
            .map(|builder| (&builder.host, builder.platforms.iter().copied().collect()))
            .collect();
        let builds = [
            (&ARM, vec![Platform::Aarch64Linux]),
            (&EXETER, vec![Platform::X8664Linux]),
            (&MAC, vec![Platform::Aarch64Darwin]),
        ];
        assert_eq!(builders, builds);
        assert_eq!((declaration.locket, declaration.serial), (FIXTURE, 0));
    }

    // Nix computes the ports an edge's firewall admits, and the edge serves the ports of the
    // declaration's table: the fixture's printed output is nix's, as a flake check pins it.
    #[test]
    fn an_edges_firewall_admits_the_ports_of_the_table_http_and_https_and_no_other() {
        let fixture = Fixture::new();
        let declaration = fixture.declaration();
        let table = Table::of(&declaration).expect("the fixture's port table");
        let mut served: BTreeSet<u16> = table.ports.keys().copied().collect();
        served.extend([edge::HTTP, edge::HTTPS]);
        for name in &declaration.edges {
            let evaluation = fixture.printed.host(&FIXTURE, name);
            let evaluation = evaluation.expect("an evaluated edge");
            let admitted: BTreeSet<u16> = evaluation.firewall.tcp.iter().copied().collect();
            assert_eq!(admitted, served, "{name}");
        }
    }

    #[test]
    fn the_declaration_is_a_function_of_the_files_and_what_exists() {
        let declared = || Fixture::new().declare().expect("the fixture's declaration");
        assert_eq!(declared(), declared());
    }

    #[test]
    fn a_locket_has_one_database_host() {
        let mut fixture = Fixture::new();
        fixture.host(&EXETER).roles.remove(&Role::Database);
        assert_matches!(fixture.declare(), Err(Error::Databases(hosts)) if hosts.is_empty());
        let mut fixture = Fixture::new();
        fixture.host(&ARM).roles.insert(Role::Database);
        assert_matches!(
            fixture.declare(),
            Err(Error::Databases(hosts)) if hosts == [ARM, EXETER]
        );
    }

    #[test]
    fn each_hosts_platform_needs_a_builder() {
        let mut fixture = Fixture::new();
        fixture.host(&MAC).roles.remove(&Role::Builder);
        assert_matches!(fixture.declare(), Err(Error::Unbuildable(host)) if host == MAC);
    }

    #[test]
    fn apps_need_a_builder() {
        let mut fixture = Fixture::new();
        for host in [ARM, EXETER, MAC] {
            fixture.host(&host).roles.remove(&Role::Builder);
        }
        assert_matches!(apps(fixture.locket()), Err(Error::NoBuilder));
    }

    #[test]
    fn an_app_is_built_on_the_first_platform_of_a_builder() {
        let mut fixture = Fixture::new();
        let built = |platform| BTreeMap::from([(SITE, platform)]);
        let apps = |fixture: &mut Fixture| apps(fixture.locket()).expect("a builder");
        assert_eq!(apps(&mut fixture), built(Platform::Aarch64Linux));
        fixture.host(&ARM).roles.remove(&Role::Builder);
        assert_eq!(apps(&mut fixture), built(Platform::X8664Linux));
    }

    #[test]
    fn an_app_may_not_take_a_components_name() {
        for name in [NIXOS, native::DATABASE] {
            let mut fixture = Fixture::new();
            let site = fixture.locket().apps.remove(&SITE).expect("the app");
            fixture.locket().apps.insert(name.clone(), site);
            assert_matches!(fixture.declare(), Err(Error::Reserved(app)) if app == name);
        }
    }

    #[test]
    fn an_apps_component_toml_may_not_state_runs() {
        let mut fixture = Fixture::new();
        let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
        let component = "memory = \"1 MiB\"\nruns = [\"nixos\"]\n".parse();
        flake.definition.component = component.expect("a `component.toml`");
        assert_matches!(fixture.declare(), Err(Error::Runs(app)) if app == SITE);
    }

    #[test]
    fn a_hostname_is_served_once() {
        let mut apps = Fixture::new();
        let mirror = apps.locket().apps[&SITE].clone();
        let name = Name::from_static("mirror");
        apps.locket().apps.insert(name.clone(), mirror);
        let flake = apps.apps[&SITE].clone();
        apps.apps.insert(name, flake);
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
            assert_matches!(fixture.declare(), Err(Error::Served(conflict)) if conflict == Conflict::Twice(name));
        }
    }

    #[test]
    fn a_hostname_served_at_the_edge_needs_an_edge() {
        let mut fixture = Fixture::new();
        fixture.host(&EXETER).roles.remove(&Role::Edge);
        let site = Hostname::from_static("site.example.org");
        assert_matches!(fixture.declare(), Err(Error::Edgeless(name)) if name == site);
    }

    #[test]
    fn no_module_serves_port_80() {
        let mut fixture = Fixture::new();
        let site = fixture.evaluation(&ARM).serve.get_mut("site.example.org");
        let ports = site.expect("arm's hostname");
        let forward = ports[&8443];
        ports.insert(80, forward);
        let name = Hostname::from_static("site.example.org");
        let redirect = Conflict::Redirect(name);
        assert_matches!(fixture.declare(), Err(Error::Served(conflict)) if conflict == redirect);
    }

    #[test]
    fn an_app_granted_unsafe_is_refused() {
        let mut fixture = Fixture::new();
        let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
        flake.definition.component.grants.r#unsafe = true;
        assert_matches!(
            fixture.declare(),
            Err(Error::Refused { component, grant: Refusal::Unsafe }) if component == SITE
        );
    }

    #[test]
    fn an_app_granted_sockets_is_refused() {
        let mut fixture = Fixture::new();
        let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
        flake.definition.component.grants.sockets = true;
        assert_matches!(
            fixture.declare(),
            Err(Error::Refused { component, grant: Refusal::Sockets }) if component == SITE
        );
    }

    #[test]
    fn an_app_that_imports_wasi_http_handler_is_refused() {
        let mut fixture = Fixture::new();
        let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
        flake
            .definition
            .world
            .imports
            .push(interface::http::HANDLER);
        let refused = fixture.declare().expect_err("refused");
        assert_matches!(
            &refused,
            Error::Refused { component, grant: Refusal::Handler } if *component == SITE
        );
        let help = "send requests through `wasi:http/client`";
        assert_eq!(refused.help().as_deref(), Some(help));
    }

    #[test]
    fn an_app_imports_none_of_lockets_interfaces_but_the_database_and_identity() {
        let internal = [
            interface::nix::COPY,
            interface::nix::CACHE,
            interface::edge::EDGE,
            interface::shell::SHELL,
            interface::kernel::APPS,
            interface::kernel::HOST,
            interface::kernel::PROGRAMS,
            interface::database::PEER,
        ];
        for import in internal {
            let mut fixture = Fixture::new();
            let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
            flake.definition.world.imports.push(import.clone());
            let refused = Refusal::Import(import.clone());
            assert_matches!(
                fixture.declare(),
                Err(Error::Refused { component, grant }) if component == SITE && grant == refused,
                "{import}"
            );
        }
        let mut fixture = Fixture::new();
        let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
        let open = [
            interface::database::READ,
            interface::database::WRITE,
            interface::key::DERIVE,
            interface::key::OPEN,
            interface::key::TOKEN,
        ];
        (flake.definition.world.imports).extend(open);
        assert_matches!(fixture.declare(), Ok(_));
    }

    #[test]
    fn an_app_exports_none_of_lockets_interfaces() {
        let mut fixture = Fixture::new();
        let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
        let shell = interface::shell::SHELL;
        flake.definition.world.exports.push(shell.clone());
        assert_matches!(
            fixture.declare(),
            Err(Error::Refused { component, grant: Refusal::Export(export) })
                if component == SITE && export == shell
        );
    }

    #[test]
    fn an_app_granted_to_write_a_topic_of_lockets_is_refused() {
        let mut fixture = Fixture::new();
        let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
        let topics = &mut flake.definition.component.grants.topics;
        topics.insert(Envelope::TOPIC, Mode::Read);
        assert_matches!(fixture.declare(), Ok(_));
        let mut fixture = Fixture::new();
        let flake = fixture.apps.get_mut(&SITE).expect("the app's flake");
        let topics = &mut flake.definition.component.grants.topics;
        topics.insert(Envelope::TOPIC, Mode::Write);
        assert_matches!(
            fixture.declare(),
            Err(Error::Refused { component, grant: Refusal::Write(topic) })
                if component == SITE && topic == Envelope::TOPIC
        );
    }

    #[test]
    fn a_served_hostname_has_no_address_record_of_its_own() {
        let mut fixture = Fixture::new();
        let mail = fixture
            .evaluation(&EXETER)
            .hostnames
            .get_mut("mail.example.org");
        let address = Record {
            kind: Kind::A,
            value: "203.0.113.7".to_owned(),
        };
        mail.expect("exeter's hostname").push(address);
        let mail = Hostname::from_static("mail.example.org");
        assert_matches!(fixture.declare(), Err(Error::Addressed(name)) if name == mail);
    }

    #[test]
    fn a_topic_is_defined_once() {
        let mut fixture = Fixture::new();
        let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
        nixos
            .component
            .topics
            .insert(Status::TOPIC, Retention::Compact);
        assert_matches!(fixture.declare(), Err(Error::DefinedTwice(topic)) if topic == Status::TOPIC);
    }

    #[test]
    fn a_component_sets_no_setting_locket_gives() {
        let mut fixture = Fixture::new();
        let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
        nixos
            .component
            .settings
            .insert("host".to_owned(), "exeter".to_owned());
        assert_matches!(
            fixture.declare(),
            Err(Error::Settled { component, setting }) if component == NIXOS && setting == "host"
        );
    }

    #[test]
    fn a_machines_vendor_has_a_provider() {
        let mut fixture = Fixture::new();
        let vendor = Name::from_static("absent");
        fixture.host(&ARM).machine = Some(Vendored {
            vendor: vendor.clone(),
            options: Provided {
                account: "acme".to_owned(),
                settings: serde_json::Map::new(),
            },
        });
        assert_matches!(
            fixture.declare(),
            Err(Error::Unprovided { host, vendor: unprovided, need: Need::Machine })
                if host == ARM && unprovided == vendor
        );
    }

    #[test]
    fn a_relay_that_no_host_serves_is_refused() {
        let mut fixture = Fixture::new();
        let relay = Hostname::from_static(RELAY);
        fixture.evaluation(&EXETER).serve.remove(&relay);
        assert_matches!(fixture.declare(), Err(Error::Unrelayed(name)) if name == relay);
    }

    #[test]
    fn a_unit_that_reaches_the_internet_needs_an_edge() {
        let mut fixture = Fixture::new();
        fixture.host(&EXETER).roles.remove(&Role::Edge);
        fixture.locket().relay = None;
        for host in [ARM, EXETER, MAC] {
            let evaluation = fixture.evaluation(&host);
            evaluation.serve.clear();
            evaluation.egress.clear();
        }
        let sync = Name::from_static("sync");
        let egress = &mut fixture.evaluation(&MAC).egress;
        egress.insert(sync.clone(), BTreeSet::new());
        assert_matches!(
            fixture.declare(),
            Err(Error::Unproxied { host, unit }) if host == MAC && unit == sync
        );
    }

    #[test]
    fn an_import_is_routed_to_one_exporter() {
        let mut fixture = Fixture::new();
        let interface = Interface::from_static("test:absent/absent@1.0.0");
        let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
        nixos.world.imports.push(interface.clone());
        assert_matches!(
            fixture.declare(),
            Err(Error::Unrouted { component, interface: unrouted })
                if component == NIXOS && unrouted == interface
        );
    }

    #[test]
    fn a_component_runs_only_on_the_lockets_hosts() {
        let mut fixture = Fixture::new();
        let studio = Name::from_static("studio");
        fixture.locket().apps.get_mut(&SITE).expect("the app").hosts = vec![studio.clone()];
        assert_matches!(
            fixture.declare(),
            Err(Error::UnknownHost { component, host }) if component == SITE && host == studio
        );
    }

    #[test]
    fn a_granted_topic_is_a_defined_topic() {
        let mut fixture = Fixture::new();
        let topic = TopicName::from_static("locket.absent.v1");
        let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
        let granted = &mut nixos.component.grants.topics;
        granted.insert(topic.clone(), Mode::Read);
        assert_matches!(
            fixture.declare(),
            Err(Error::UnknownTopic { component, topic: unknown })
                if component == NIXOS && unknown == topic
        );
    }

    #[test]
    fn native_components_run_on_every_host_and_at_the_operators_site() {
        let declaration = Fixture::new().declaration();
        for name in native::components(&[]).keys() {
            let component = &declaration.components[name];
            assert_eq!(component.hosts, [ARM, EXETER, MAC]);
            assert!(component.operator, "`{name}`");
        }
    }

    #[test]
    fn release_components_run_where_their_runs_place_them() {
        let released = (Fixture::new().declaration().components.into_iter())
            .filter(|(_, component)| component.instance.source == declaration::Source::Release);
        let placed: BTreeMap<Name, (Vec<Name>, bool)> = released
            .map(|(name, component)| (name, (component.hosts, component.operator)))
            .collect();
        let expected = BTreeMap::from([
            (CLOUDFLARE, (vec![], true)),
            (EDGE, (vec![ARM, EXETER, MAC], true)),
            (GOOGLE_CLOUD, (vec![], true)),
            (Name::from_static("nix"), (vec![ARM, EXETER, MAC], false)),
            (Name::from_static("nix-darwin"), (vec![MAC], false)),
            (NIXOS, (vec![ARM, EXETER], false)),
            (Name::from_static("shell"), (vec![ARM, EXETER, MAC], false)),
        ]);
        assert_eq!(placed, expected);
    }

    #[test]
    fn a_host_nix_did_not_evaluate_runs_its_image() {
        let mut fixture = Fixture::new();
        let hosts = fixture.printed.hosts.get_mut(&FIXTURE);
        hosts.expect("the fixture's hosts").remove(&MAC);
        let image = declaration::Host {
            id: fixture.seed(&MAC).id(),
            platform: Platform::Aarch64Darwin,
            system: None,
            machine: None,
            serve: BTreeMap::new(),
            egress: BTreeMap::new(),
        };
        assert_eq!(fixture.declaration().hosts[&MAC], image);
        let (secrets, _) = fixture.manifest().secrets().expect("the secrets");
        assert!(secrets.iter().all(|secret| secret.host != MAC));
    }

    #[test]
    fn a_bucket_writer_is_issued_tokens_at_the_lockets_relay() {
        let declared = Fixture::new().declare().expect("the fixture's declaration");
        let buckets = declared.buckets.values().flatten();
        let issuers: BTreeSet<&str> = buckets.map(|bucket| bucket.issuer.as_str()).collect();
        assert_eq!(issuers, BTreeSet::from(["https://relay.example.org"]));
    }

    /// Returns the item `item` of `edge` in `declaration`, sealed to each host.
    fn sealed<'a>(declaration: &'a Declaration, item: &str) -> &'a BTreeMap<Name, Vec<u8>> {
        match declaration.components[&EDGE].sealed.get(item) {
            Some(Item(sealed)) => sealed,
            None => panic!("`edge` has no item `{item}`"),
        }
    }

    /// Returns the PEM of the key that `opened`, an item opened, holds.
    fn pem(opened: &[u8]) -> &str {
        std::str::from_utf8(opened).expect("a key's PEM")
    }

    /// Returns the component of `declaration` to which the sealed files of `host` are sealed,
    /// and the files, opened with the seed of the fixture's `host`.
    fn placed(fixture: &Fixture, declaration: &Declaration, host: &Name) -> (Name, Secrets) {
        let sealed = (declaration.components.iter())
            .find_map(|(name, component)| Some((name, component.sealed.get(ITEM)?.0.get(host)?)));
        let (name, sealed) = sealed.expect("the host's sealed files");
        let opened = Item::open(&fixture.seed(host), name, ITEM, sealed).expect("it opens");
        let secrets = schema::decode(&opened).expect("a host's sealed files");
        (name.clone(), secrets)
    }

    #[test]
    fn a_hosts_sealed_files_and_buckets_are_one_item_of_the_component_that_places_them() {
        let fixture = Fixture::new();
        let (secrets, _) = fixture.manifest().secrets().expect("the secrets");
        let opened = (secrets.iter())
            .filter_map(|secret| match &secret.source {
                Source::Sealed(file) => {
                    let value = format!("{}-value", secret.path);
                    Some((file.clone(), zeroize::Zeroizing::new(value.into_bytes())))
                }
                Source::Derived(_) => None,
            })
            .collect();
        let declared = fixture.manifest().declare(&fixture.root, &opened);
        let declared = declared.expect("the fixture's declaration");
        let audience = "https://iam.googleapis.com/fixture";
        let access = BucketAccess {
            host: Some(EXETER.to_string()),
            name: "backup".to_owned(),
            writer: format!("component:{NIXOS}@exeter"),
            url: "gs://acme-fixture-exeter-backup".to_owned(),
            audience: audience.to_owned(),
            environment: vec![("KEY".to_owned(), "value".to_owned())],
            files: vec![("credentials.json".to_owned(), "{}".to_owned())],
        };
        let declaration = declared.declaration(&fixture.root, &[access]);
        let declaration = declaration.expect("the declaration");
        let (placer, secrets) = placed(&fixture, &declaration, &EXETER);
        assert_eq!(placer, NIXOS);
        let file = |path: &str, value: &str| (path.to_owned(), value.as_bytes().to_vec());
        let password = fixture.seed(&EXETER).password("backup-password");
        let expected = Secrets {
            files: BTreeMap::from([
                file("alice/token", "alice/token-value"),
                file("backup-key", "backup-key-value"),
                file("backup-password", &password),
                file("buckets/backup/credentials.json", "{}"),
                file("buckets/backup/environment", "KEY=value\n"),
                file("buckets/backup/url", "gs://acme-fixture-exeter-backup"),
                file("resend-key", "resend-key-value"),
            ]),
            tokens: BTreeMap::from([("buckets/backup/token".to_owned(), audience.to_owned())]),
        };
        assert_eq!(secrets, expected);
        let writers = declared.buckets.values().flatten();
        let writers = writers.flat_map(|bucket| &bucket.writers);
        let writers: Vec<&str> = writers.map(|writer| writer.subject.as_str()).collect();
        assert_eq!(writers, [format!("component:{NIXOS}@exeter")]);
        let (_, mac) = placed(&fixture, &declaration, &MAC);
        assert_eq!(
            mac.files.keys().collect::<Vec<_>>(),
            ["alice/token", "sync-key"]
        );
    }

    #[test]
    fn a_certificates_key_is_sealed_to_every_edge_and_the_host_that_serves_its_name() {
        let fixture = Fixture::new();
        let locket = fixture.root.child(&FIXTURE);
        let declaration = fixture.declaration();
        let holders = |name: &str| {
            let item = certificate_key(&name.parse().expect("a hostname"));
            sealed(&declaration, &item)
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(holders("site.example.org"), [ARM, EXETER]);
        assert_eq!(holders("mail.example.org"), [EXETER]);
        assert_eq!(holders(HOSTNAME.as_str()), [EXETER]);
        let item = certificate_key(&Hostname::from_static("site.example.org"));
        let derived = locket.named_p256_key("certificate site.example.org");
        for (host, bytes) in sealed(&declaration, &item) {
            let seed = fixture.seed(host);
            let opened = Item::open(&seed, &EDGE, &item, bytes).expect("it opens");
            let key = p256::ecdsa::SigningKey::from_pkcs8_pem(pem(&opened)).expect("a P-256 key");
            assert_eq!(key.verifying_key(), derived.verifying_key());
            let other = fixture.seed(&MAC);
            assert!(Item::open(&other, &EDGE, &item, bytes).is_err());
        }
    }

    #[test]
    fn the_acme_accounts_key_is_sealed_to_the_orderer_alone() {
        let fixture = Fixture::new();
        let locket = fixture.root.child(&FIXTURE);
        let declaration = fixture.declaration();
        let account = sealed(&declaration, ACCOUNT_KEY);
        assert_eq!(account.keys().collect::<Vec<_>>(), [&EXETER]);
        let seed = fixture.seed(&EXETER);
        let opened = Item::open(&seed, &EDGE, ACCOUNT_KEY, &account[&EXETER]);
        let key = p256::ecdsa::SigningKey::from_pkcs8_pem(pem(&opened.expect("it opens")));
        let derived = locket.named_p256_key("acme");
        assert_eq!(
            key.expect("a P-256 key").verifying_key(),
            derived.verifying_key()
        );
    }

    #[test]
    fn a_bucket_writer_needs_the_lockets_relay_to_issue_its_tokens() {
        let mut fixture = Fixture::new();
        fixture.locket().relay = None;
        assert_matches!(fixture.declare(), Err(Error::Unissued(host)) if host == EXETER);
    }

    #[test]
    fn an_access_to_a_bucket_not_declared_is_refused() {
        let fixture = Fixture::new();
        let declared = fixture.declare().expect("the fixture's declaration");
        let access = BucketAccess {
            host: Some(EXETER.to_string()),
            name: "elsewhere".to_owned(),
            writer: format!("component:{NIXOS}@exeter"),
            url: "gs://elsewhere".to_owned(),
            audience: "https://iam.googleapis.com/fixture".to_owned(),
            environment: Vec::new(),
            files: Vec::new(),
        };
        assert_matches!(
            declared.declaration(&fixture.root, &[access]),
            Err(Error::UnknownBucket { host: Some(host), bucket }) if host == "exeter" && bucket == "elsewhere"
        );
    }

    #[test]
    fn the_lockets_bucket_is_written_by_each_members_database_with_its_own_audience() {
        let mut fixture = Fixture::new();
        fixture.locket().bucket = Some(Vendored {
            vendor: GOOGLE_CLOUD,
            options: BucketOptions {
                account: "acme".to_owned(),
                bucket: "bodies".to_owned(),
            },
        });
        fixture.host(&ARM).roles.insert(Role::Replica);
        let declared = fixture.declare().expect("the fixture's declaration");
        let lockets = declared.buckets.values().flatten();
        let [locket] = <[&bucket::Bucket; 1]>::try_from(
            lockets
                .filter(|bucket| bucket.host.is_none())
                .collect::<Vec<_>>(),
        )
        .expect("one record of the locket's bucket");
        let writers: Vec<&str> = (locket.writers.iter())
            .map(|writer| writer.subject.as_str())
            .collect();
        assert_eq!(
            writers,
            ["component:database@arm", "component:database@exeter"]
        );
        let access = |host: &Name| BucketAccess {
            host: None,
            name: "bodies".to_owned(),
            writer: format!("component:database@{host}"),
            url: "gs://acme-fixture-bodies".to_owned(),
            audience: format!("https://iam.googleapis.com/{host}"),
            environment: Vec::new(),
            files: Vec::new(),
        };
        let declaration = declared.declaration(&fixture.root, &[access(&ARM), access(&EXETER)]);
        let declaration = declaration.expect("the declaration");
        let audience = |host: &Name| (host.clone(), access(host).audience);
        let bucket = declaration::Bucket {
            url: "gs://acme-fixture-bodies".to_owned(),
            audiences: BTreeMap::from([audience(&ARM), audience(&EXETER)]),
        };
        let granted = &declaration.components[&native::DATABASE]
            .instance
            .grants
            .http;
        let granted: Vec<String> = granted.iter().map(ToString::to_string).collect();
        assert_eq!(granted, ["storage.googleapis.com", "sts.googleapis.com"]);
        assert_eq!(
            (declaration.bucket, declaration.replicas),
            (Some(bucket), vec![ARM])
        );
    }

    #[test]
    fn the_commands_kernel_runs_each_accounts_provider() {
        let mut fixture = Fixture::new();
        let deployer = Name::from_static("deployer");
        let definition = Definition {
            world: World::default(),
            component: "memory = \"1 MiB\"\nruns = [\"command\"]\n"
                .parse()
                .expect("its file"),
        };
        fixture.release.insert(deployer.clone(), definition);
        let tokens = BTreeMap::from([
            (CLOUDFLARE, "cloudflare-token".to_owned()),
            (GOOGLE_CLOUD, "google-token".to_owned()),
        ]);
        let locket = &fixture.files.lockets[&FIXTURE];
        let run = command(locket, &fixture.release, &tokens).expect("the command's");
        let token = |name: &Name| {
            run[name]
                .instance
                .settings
                .get(schema::setting::TOKEN)
                .map(String::as_str)
        };
        assert_eq!(
            run.keys().collect::<Vec<_>>(),
            [&CLOUDFLARE, &deployer, &EDGE, &GOOGLE_CLOUD]
        );
        assert_eq!(token(&CLOUDFLARE), Some("cloudflare-token"));
        assert_eq!(token(&GOOGLE_CLOUD), Some("google-token"));
        assert_eq!(token(&deployer), None);
    }

    #[test]
    fn the_declaration_lists_each_component_the_command_runs_at_the_operators_site() {
        let fixture = Fixture::new();
        let locket = &fixture.files.lockets[&FIXTURE];
        let tokens = BTreeMap::from([(CLOUDFLARE, "cloudflare-token".to_owned())]);
        let run = command(locket, &fixture.release, &tokens).expect("the command's");
        let declaration = fixture.declaration();
        let operators: Vec<&Name> = (declaration.components.iter())
            .filter(|(_, component)| component.operator)
            .map(|(name, _)| name)
            .collect();
        let natives = native::components(&[]);
        let mut expected: Vec<&Name> = run.keys().chain(natives.keys()).collect();
        expected.sort();
        assert_eq!(operators, expected);
        for (name, component) in &run {
            let declared = &declaration.components[name];
            let (declared, run) = (&declared.instance, &component.instance);
            assert_eq!(
                (&declared.world, &declared.grants),
                (&run.world, &run.grants)
            );
            assert!(
                !declared.settings.contains_key(schema::setting::TOKEN),
                "`{name}`"
            );
        }
        assert!(declaration.components[&CLOUDFLARE].hosts.is_empty());
        assert!(!declaration.components[&SITE].operator);
    }

    #[test]
    fn a_host_named_operator_is_refused() {
        let mut fixture = Fixture::new();
        let arm = fixture.locket().hosts[&ARM].clone();
        fixture.locket().hosts.insert(OPERATOR, arm);
        assert_matches!(fixture.declare(), Err(Error::ReservedHost(host)) if host == OPERATOR);
    }

    #[test]
    fn a_guest_whose_macs_evaluation_names_no_path_for_its_credential_is_refused() {
        let mut fixture = Fixture::new();
        fixture.host(&ARM).guest = Some(Guest {
            host: MAC,
            memory: bytesize::ByteSize::gib(4),
            disk: bytesize::ByteSize::gib(20),
        });
        assert_matches!(
            fixture.declare(),
            Err(Error::Uncredentialed { mac, guest }) if mac == MAC && guest == ARM
        );
    }

    #[test]
    fn a_guests_credential_is_sealed_to_its_mac_alone_and_no_provider_creates_it() {
        let mut fixture = Fixture::new();
        let guest = |host: Name| Guest {
            host,
            memory: bytesize::ByteSize::gib(4),
            disk: bytesize::ByteSize::gib(20),
        };
        fixture.host(&ARM).guest = Some(guest(MAC));
        let path = "arm.cred";
        (fixture.evaluation(&MAC).credentials).insert(ARM, path.to_owned());
        let declared = fixture.declare().expect("the fixture's declaration");
        assert!(declared.machines.is_empty(), "{:?}", declared.machines);
        let declaration = fixture.declaration();
        assert_eq!(declaration.hosts[&ARM].machine, None);
        let items =
            (declaration.components.values()).filter_map(|component| component.sealed.get(ITEM));
        let hosts: Vec<&Name> = items.flat_map(|item| item.0.keys()).collect();
        assert!(hosts.contains(&&MAC) && !hosts.contains(&&ARM), "{hosts:?}");
        let (_, secrets) = placed(&fixture, &declaration, &MAC);
        let credential = Credential::<identity::Host>::try_from(&secrets.files[path][..]);
        let credential = credential.expect("the guest's credential, its encoding");
        assert_eq!(credential.seed().id(), fixture.seed(&ARM).id());
        for host in [EXETER, Name::from_static("studio")] {
            fixture.host(&ARM).guest = Some(guest(host.clone()));
            assert_matches!(
                fixture.declare(),
                Err(Error::Unhosted { guest, host: named }) if guest == ARM && named == host
            );
        }
    }

    #[test]
    fn a_guest_has_no_providers_machine() {
        let mut fixture = Fixture::new();
        fixture.host(&ARM).guest = Some(Guest {
            host: MAC,
            memory: bytesize::ByteSize::gib(4),
            disk: bytesize::ByteSize::gib(20),
        });
        fixture.host(&ARM).machine = Some(Vendored {
            vendor: GOOGLE_CLOUD,
            options: Provided {
                account: "acme".to_owned(),
                settings: serde_json::Map::new(),
            },
        });
        assert_matches!(fixture.declare(), Err(Error::Guested(host)) if host == ARM);
    }

    #[test]
    fn a_providers_machine_is_only_a_nixos_hosts() {
        let mut fixture = Fixture::new();
        fixture.host(&MAC).machine = Some(Vendored {
            vendor: GOOGLE_CLOUD,
            options: Provided {
                account: "acme".to_owned(),
                settings: serde_json::Map::new(),
            },
        });
        assert_matches!(fixture.declare(), Err(Error::Imageless(host)) if host == MAC);
    }

    #[test]
    fn a_provided_hosts_credential_is_declared_apart_from_its_machine() {
        let mut fixture = Fixture::new();
        fixture.host(&EXETER).machine = Some(Vendored {
            vendor: GOOGLE_CLOUD,
            options: Provided {
                account: "acme".to_owned(),
                settings: serde_json::Map::new(),
            },
        });
        fixture.host(&ARM).guest = Some(Guest {
            host: MAC,
            memory: bytesize::ByteSize::gib(4),
            disk: bytesize::ByteSize::gib(20),
        });
        (fixture.evaluation(&MAC).credentials).insert(ARM, "arm.cred".to_owned());
        let declared = fixture.declare().expect("the fixture's declaration");
        let acme = fixture.account(&GOOGLE_CLOUD, "acme");
        let machines = declared.machines[&acme].iter();
        assert_eq!(
            machines.map(|machine| &machine.host).collect::<Vec<_>>(),
            ["exeter"]
        );
        assert_eq!(declared.credentials.keys().collect::<Vec<_>>(), [&EXETER]);
        let credential =
            Credential::<identity::Host>::try_from(declared.credentials[&EXETER].as_slice());
        let credential = credential.expect("the host's credential");
        assert_eq!(credential.seed().id(), fixture.seed(&EXETER).id());
    }

    #[test]
    fn only_an_edge_admits_ports_from_the_internet() {
        let mut fixture = Fixture::new();
        for host in [ARM, EXETER] {
            fixture.host(&host).machine = Some(Vendored {
                vendor: GOOGLE_CLOUD,
                options: Provided {
                    account: "acme".to_owned(),
                    settings: serde_json::Map::new(),
                },
            });
        }
        let declared = fixture.declare().expect("the fixture's declaration");
        let acme = fixture.account(&GOOGLE_CLOUD, "acme");
        let machines = declared.machines[&acme].iter();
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
        let edge = &Fixture::new().declaration().components[&EDGE];
        assert_eq!(edge.hosts, [ARM, EXETER, MAC]);
    }

    /// Returns the name of any host of the fixture, or of a host it lacks.
    fn any_host_name() -> impl Strategy<Value = Name> {
        select(vec![ARM, EXETER, MAC, Name::from_static("studio")])
    }

    /// Returns any machine: none, or a machine in any account of a vendor.
    fn any_machine() -> impl Strategy<Value = Option<Vendored<Provided>>> {
        let vendor = select(vec![GOOGLE_CLOUD, CLOUDFLARE, Name::from_static("github")]);
        let account = select(vec!["acme", "example.org", "elsewhere"]);
        let provided = (vendor, account).prop_map(|(vendor, account)| {
            let account = account.to_owned();
            let settings = serde_json::Map::new();
            let options = Provided { account, settings };
            Vendored { vendor, options }
        });
        proptest::option::of(provided)
    }

    /// Returns any guest of any host, or none.
    fn any_guest() -> impl Strategy<Value = Option<Guest>> {
        let guest = any_host_name().prop_map(|host| {
            let (memory, disk) = (bytesize::ByteSize::gib(4), bytesize::ByteSize::gib(20));
            Guest { host, memory, disk }
        });
        proptest::option::of(guest)
    }

    /// A host of the fixture as a generated locket configures it, and whether nix evaluated it.
    #[derive(Debug, Clone)]
    struct Shape {
        platform: Platform,
        roles: BTreeSet<Role>,
        machine: Option<Vendored<Provided>>,
        guest: Option<Guest>,
        evaluated: bool,
    }

    /// Returns any shape of a host.
    fn any_shape() -> impl Strategy<Value = Shape> {
        let platforms = [
            Platform::Aarch64Linux,
            Platform::X8664Linux,
            Platform::Aarch64Darwin,
        ];
        let roles = [Role::Database, Role::Replica, Role::Builder, Role::Edge];
        let roles = btree_set(select(roles.to_vec()), 0..=4);
        let shape = (
            select(platforms.to_vec()),
            roles,
            any_machine(),
            any_guest(),
            any::<bool>(),
        );
        shape.prop_map(|(platform, roles, machine, guest, evaluated)| Shape {
            platform,
            roles,
            machine,
            guest,
            evaluated,
        })
    }

    /// Returns any access a provider may return for a bucket, named by any host or none, for any
    /// writer.
    fn any_access() -> impl Strategy<Value = BucketAccess> {
        let host = proptest::option::of(select(vec!["exeter", "arm", "studio", "no host"]));
        let name = select(vec!["backup", "elsewhere", "store"]);
        let writer = select(vec![
            "component:nixos@exeter",
            "component:database@arm",
            "component:database@exeter",
            "component:nixos@studio",
        ]);
        (host, name, writer).prop_map(|(host, name, writer)| BucketAccess {
            host: host.map(str::to_owned),
            name: name.to_owned(),
            writer: writer.to_owned(),
            url: "gs://bucket".to_owned(),
            audience: "https://iam.googleapis.com/fixture".to_owned(),
            environment: Vec::new(),
            files: Vec::new(),
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn any_evaluated_locket_declares_or_is_refused(
            shapes in vec(any_shape(), 3),
            relay in any::<bool>(),
            app in vec(any_host_name(), 0..3),
            vendors in btree_set(select(vec![GOOGLE_CLOUD, CLOUDFLARE]), 0..=2),
            bucket in proptest::option::of((select(vec![GOOGLE_CLOUD, CLOUDFLARE]), select(vec!["acme", "elsewhere"]))),
            accessed in vec(any_access(), 0..3),
        ) {
            let mut fixture = Fixture::new();
            for (name, shape) in [ARM, EXETER, MAC].into_iter().zip(shapes) {
                let host = fixture.host(&name);
                host.platform = shape.platform;
                host.roles = shape.roles;
                host.machine = shape.machine;
                host.guest = shape.guest;
                if !shape.evaluated {
                    let hosts = fixture.printed.hosts.get_mut(&FIXTURE);
                    hosts.expect("the fixture's hosts").remove(&name);
                }
            }
            let locket = fixture.locket();
            if !relay {
                locket.relay = None;
            }
            locket.apps.get_mut(&SITE).expect("the app").hosts = app;
            locket.accounts.retain(|vendor, _| vendors.contains(vendor));
            locket.bucket = bucket.map(|(vendor, account)| {
                let (account, bucket) = (account.to_owned(), "store".to_owned());
                Vendored { vendor, options: BucketOptions { account, bucket } }
            });
            if let Ok(declared) = fixture.declare() {
                prop_assert_eq!(declared.hosts().count(), 3);
                let completed = declared.declaration(&fixture.root, &accessed);
                let refused_only_by_bucket = matches!(completed, Ok(_) | Err(Error::UnknownBucket { .. }));
                prop_assert!(refused_only_by_bucket);
            }
        }
    }
}
