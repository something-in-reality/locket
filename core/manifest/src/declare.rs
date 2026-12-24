//! The declaration computed from the files, nix's evaluation and the locket's keys.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Format as _, Root, Seed};
use schema::declaration::{self, Declaration, NAMESPACE, Ports, Secret};
use schema::dns::{Kind, Record};
use schema::interface::{self, builder::STORE};
use schema::proxy::{self, PROXY, Table};
use schema::{Hostname, Name, native, setting};

use crate::files::filed;
use crate::keys::{HostKeys, Keys};
use crate::locket::BUILDER;
use crate::{
    Account, At, Class, Definition, Error, Evaluation, Locket, Machine, Manifest, Need, Place,
    Printed, Runs, SecretFile, accounts,
};

/// The declaration of the files, and what a person should know of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub declaration: Declaration,
    /// The sealed files that no locket of the directory reads.
    pub unread: Vec<SecretFile>,
}

/// Checks that exactly one component answers each import that is not WASI's, which the kernel answers.
fn answered(components: &BTreeMap<Name, declaration::Component>) -> Result<(), Error> {
    let imports = components.iter().flat_map(|(name, component)| {
        let imports = component.instance.world.imports.iter();
        imports.map(move |import| (name, import))
    });
    let mut imports = imports.filter(|(_, import)| import.namespace() != "wasi");
    match imports.find(|(_, import)| declaration::answering(components, import).is_none()) {
        Some((component, interface)) => Err(Error::Unanswered {
            component: component.clone(),
            interface: interface.clone(),
        }),
        None => Ok(()),
    }
}

fn provides(accounts: &BTreeSet<Account>, name: &Name) -> bool {
    accounts.iter().any(|account| account.vendor == *name)
}

pub(crate) fn evaluations<'a>(
    locket: &'a Locket,
    printed: &'a Printed,
) -> BTreeMap<&'a Name, &'a Evaluation> {
    let hosts = locket.hosts.keys();
    hosts
        .filter_map(|name| Some((name, printed.hosts.get(name)?)))
        .collect()
}

/// Returns the hosts of `locket` that each component of `release` runs on, according to its `runs`:
/// each host of a class it lists, or the builder's.
pub(crate) fn placements(
    locket: &Locket,
    release: &BTreeMap<Name, Definition>,
) -> BTreeMap<Name, Vec<Name>> {
    let accounts = accounts(locket);
    release
        .iter()
        .map(|(component, definition)| {
            let runs = &definition.component.runs;
            let controller = runs.lists(Place::Account) && provides(&accounts, component);
            let builder = controller || runs.lists(Place::Builder);
            let hosts = locket.hosts.iter().filter(|(name, host)| {
                runs.lists(Place::Class(Class::from(host.platform)))
                    || (builder && locket.builder.as_ref() == Some(name))
            });
            let hosts = hosts.map(|(name, _)| name.clone()).collect();
            (component.clone(), hosts)
        })
        .collect()
}

impl Manifest<'_> {
    /// Returns the declaration of the files. What only the locket's key makes is made with `root`, or is
    /// what the declaration `before` has.
    pub fn declare(
        &self,
        root: Option<&Seed<Root>>,
        before: Option<&Declaration>,
    ) -> Result<Declared, Error> {
        let Manifest {
            files,
            release,
            printed,
            ..
        } = *self;
        let locket = &files.locket;
        locket.continues(before)?;
        let evaluations = evaluations(locket, printed);
        let (builder, database) = named(locket)?;
        let storage = locket.storage.clone().ok_or(Error::NoStorage)?;
        let secrets = self.secrets()?;
        let keys = Keys {
            locket,
            root,
            before,
        };
        networks(locket, &evaluations)?;
        let placements = placements(locket, release);
        let components = self.components(&placements, database)?;
        answered(&components)?;
        let providers = Providers {
            locket,
            placements: &placements,
            accounts: accounts(locket),
        };
        let hosts = hosts(&providers, &keys, printed)?;
        let signer = declaration::exporter(&components, builder, &STORE);
        let signer = signer.map_err(|source| Error::Unserved {
            host: builder.clone(),
            source: Box::new(source),
        })?;
        let mut declaration = Declaration {
            locket: locket.name.clone(),
            serial: 1,
            hosts,
            database: database.clone(),
            storage: declaration::Storage {
                address: storage,
                audience: None,
            },
            builder: declaration::Builder {
                host: builder.clone(),
                key: keys.builder(builder, signer)?,
            },
            proxy: locket.proxy.clone(),
            accounts: BTreeMap::new(),
            components,
            losing: BTreeSet::new(),
        };
        let table = Table::of(&declaration)?;
        certify(&mut declaration, &table);
        credentials(&mut declaration, &keys)?;
        for Account {
            vendor,
            name,
            settings,
        } in accounts(locket)
        {
            let vendor = declaration.accounts.entry(vendor).or_default();
            vendor.insert(name, settings);
        }
        let filed = |file: &SecretFile| Secret::File {
            path: file.to_string(),
            sealed: files.sealed[file].encode(),
        };
        for (vendor, file) in self.tokens()? {
            let controller = declaration.components.get_mut(&vendor);
            let controller =
                controller.expect("the component of a vendor with an account is placed");
            for host in controller.hosts.clone() {
                give(controller, setting::TOKEN.to_owned(), host, filed(&file));
            }
        }
        let opened =
            (secrets.iter()).map(|secret| (&secret.host, secret.path.clone(), filed(&secret.file)));
        let passwords = evaluations.iter().flat_map(|(host, evaluation)| {
            let buckets = evaluation.buckets.keys();
            buckets.map(|bucket| {
                let password = Secret::Password(bucket.clone());
                (*host, format!("buckets/{bucket}/password"), password)
            })
        });
        for (host, path, secret) in opened.chain(passwords) {
            let switcher = Class::from(locket.hosts[host].platform).switcher();
            let switcher = declaration.components.get_mut(&switcher);
            let switcher = switcher.expect("the component that switches a host is declared");
            give(switcher, path, host.clone(), secret);
        }
        Ok(Declared {
            declaration,
            unread: self.unread(),
        })
    }

    fn components(
        &self,
        placements: &BTreeMap<Name, Vec<Name>>,
        database: &Name,
    ) -> Result<BTreeMap<Name, declaration::Component>, Error> {
        let locket = &self.files.locket;
        let every: Vec<Name> = locket.hosts.keys().cloned().collect();
        let natives = native::components(&every, database);
        let mut components = natives.clone();
        for (name, definition) in self.release {
            let hosts = placements[name].clone();
            if hosts.is_empty() {
                continue;
            }
            let source = declaration::Source::Release;
            let values = definition.component.settings.clone();
            let component = component(name, definition, source, hosts, values)?;
            components.insert(name.clone(), component);
        }
        for (name, app) in &locket.apps {
            let lockets = self.release.contains_key(name) || natives.contains_key(name);
            if lockets || *name == NAMESPACE {
                return Err(Error::Reserved(name.clone()));
            }
            let Some(flake) = self.apps.get(name) else {
                continue;
            };
            let definition = &flake.definition;
            if definition.component.runs != Runs::Placed {
                return Err(Error::Runs(name.clone()));
            }
            let source = declaration::Source::Store(flake.built.clone());
            let values = definition.component.settings.clone();
            let hosts = app.hosts.clone();
            let mut component = component(name, definition, source, hosts, values)?;
            component.hostnames = app.hostnames.clone();
            components.insert(name.clone(), component);
        }
        owned(&components)?;
        Ok(components)
    }
}

fn owned(components: &BTreeMap<Name, declaration::Component>) -> Result<(), Error> {
    let mut defined = BTreeSet::new();
    for (name, component) in components {
        for topic in component.topics.keys() {
            if topic.namespace() == NAMESPACE {
                return Err(Error::Reserving {
                    component: name.clone(),
                    topic: topic.clone(),
                });
            }
            if !defined.insert(topic) {
                return Err(Error::DefinedTwice(topic.clone()));
            }
        }
    }
    Ok(())
}

fn named(locket: &Locket) -> Result<(&Name, &Name), Error> {
    let database = locket.database.as_ref().ok_or(Error::NoDatabase)?;
    let builder = locket.builder.as_ref().ok_or(Error::NoBuilder)?;
    if let Some((name, app)) = locket.apps.iter().find(|(_, app)| app.hosts.len() != 1) {
        return Err(Error::Several {
            app: name.clone(),
            hosts: app.hosts.len(),
        });
    }
    let apps = locket.apps.iter();
    let apps = apps.flat_map(|(name, app)| app.hosts.iter().map(move |host| (name, host)));
    let named = [
        (&BUILDER, Some(builder)),
        (&native::DATABASE, Some(database)),
        (&PROXY, locket.proxy.as_ref()),
    ];
    let mut named = (named.into_iter())
        .filter_map(|(component, host)| Some((component, host?)))
        .chain(apps);
    match named.find(|(_, host)| !locket.hosts.contains_key(*host)) {
        Some((component, host)) => Err(Error::UnknownHost {
            component: component.clone(),
            host: host.clone(),
        }),
        None => Ok((builder, database)),
    }
}

fn modules<'a>(evaluations: &BTreeMap<&'a Name, &'a Evaluation>) -> Vec<&'a Hostname> {
    let serve = evaluations
        .values()
        .flat_map(|evaluation| evaluation.serve.iter());
    let served = serve.filter(|(_, ports)| !ports.is_empty());
    served.map(|(name, _)| name).collect()
}

/// Returns the hostnames of the apps, and those that a module serves on a port.
pub(crate) fn served<'a>(
    locket: &'a Locket,
    evaluations: &BTreeMap<&'a Name, &'a Evaluation>,
) -> BTreeSet<&'a Hostname> {
    let apps = locket.apps.values().flat_map(|app| app.hostnames.iter());
    apps.chain(modules(evaluations)).collect()
}

struct Providers<'a> {
    locket: &'a Locket,
    placements: &'a BTreeMap<Name, Vec<Name>>,
    accounts: BTreeSet<Account>,
}

impl Providers<'_> {
    fn account(
        &self,
        host: &Name,
        need: Need,
        vendor: &Name,
        account: &str,
    ) -> Result<Account, Error> {
        let placed = (self.placements.get(vendor)).is_some_and(|hosts| !hosts.is_empty());
        if !placed {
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

fn hosts(
    providers: &Providers<'_>,
    keys: &Keys<'_>,
    printed: &Printed,
) -> Result<BTreeMap<Name, declaration::Host>, Error> {
    let hosts = providers.locket.hosts.iter().map(|(name, host)| {
        let evaluation = printed.hosts.get(name);
        let machine = host.machine.as_ref();
        let machine = machine.map(|configured| machine_of(providers, printed, name, configured));
        if host.users.iter().any(|user| user.as_str() == "root") {
            return Err(Error::Root(name.clone()));
        }
        let HostKeys { id, key, tokens } = keys.host(name)?;
        let declared = declaration::Host {
            id,
            key,
            tokens,
            platform: host.platform,
            system: evaluation.map(Evaluation::built),
            boots: evaluation.and_then(|evaluation| evaluation.boots.clone()),
            machine: machine.transpose()?,
            serve: evaluation
                .map(|evaluation| evaluation.serve.clone())
                .unwrap_or_default(),
            records: evaluation
                .map(|evaluation| evaluation.records.clone())
                .unwrap_or_default(),
            buckets: match evaluation {
                Some(evaluation) => buckets(providers, name, evaluation)?,
                None => BTreeMap::new(),
            },
            users: host.users.iter().cloned().collect(),
        };
        Ok((name.clone(), declared))
    });
    hosts.collect()
}

fn machine_of(
    providers: &Providers<'_>,
    printed: &Printed,
    host: &Name,
    configured: &Machine,
) -> Result<declaration::Machine, Error> {
    let locket = providers.locket;
    let image = printed.images.get(&locket.hosts[host].platform);
    let image = image.ok_or_else(|| Error::Imageless(host.clone()))?;
    let provider = &configured.vendor;
    let place = match &configured.at {
        At::Host(on) => {
            let on_it = |hosts: &Vec<Name>| hosts.contains(on);
            if !providers.placements.get(provider).is_some_and(on_it) {
                return Err(Error::Unhosted {
                    host: host.clone(),
                    on: on.clone(),
                    provider: provider.clone(),
                });
            }
            on.to_string()
        }
        At::Account(account) => {
            providers
                .account(host, Need::Machine, provider, account)?
                .name
        }
    };
    let ports = match printed.hosts.get(host) {
        Some(evaluation) if locket.proxy.as_ref() == Some(host) => evaluation.firewall.clone(),
        _ => Ports::default(),
    };
    Ok(declaration::Machine {
        provider: provider.clone(),
        place,
        settings: serde_json::Value::Object(configured.settings.clone()).to_string(),
        ports,
        image: image.into(),
    })
}

/// Gives the credential of each machine to the component that makes the machine.
fn credentials(declaration: &mut Declaration, keys: &Keys<'_>) -> Result<(), Error> {
    for (name, host) in &keys.locket.hosts {
        let Some(Machine { vendor, at, .. }) = &host.machine else {
            continue;
        };
        let component = declaration.components.get_mut(vendor);
        let component = component.expect("a machine's vendor is a component that is placed");
        let on = match at {
            At::Host(on) => vec![on.clone()],
            At::Account(_) => component.hosts.clone(),
        };
        for on in on {
            let credential = keys.credential(name, vendor, &on)?;
            give(component, declaration::credential(name), on, credential);
        }
    }
    Ok(())
}

fn buckets(
    providers: &Providers<'_>,
    host: &Name,
    evaluation: &Evaluation,
) -> Result<BTreeMap<String, declaration::Bucket>, Error> {
    let locket = providers.locket;
    let relay = locket.relay_url().as_ref().map(identity::issuer);
    let component = Class::from(locket.hosts[host].platform).switcher();
    let buckets = evaluation.buckets.iter().map(|(name, options)| {
        let need = Need::Bucket(name.clone());
        let place = (providers.account(host, need, &options.vendor, &options.account)?).name;
        let placement = schema::Placement {
            component: component.clone(),
            host: host.clone(),
        };
        let writer = declaration::Writer {
            issuer: relay.clone().ok_or_else(|| Error::Unissued(host.clone()))?,
            subject: schema::Caller::Component(placement).to_string(),
        };
        let bucket = declaration::Bucket {
            provider: options.vendor.clone(),
            name: format!("{place}-{}-{host}-{name}", locket.name),
            place,
            writer,
        };
        Ok((name.clone(), bucket))
    });
    buckets.collect()
}

fn give(component: &mut declaration::Component, item: String, host: Name, secret: Secret) {
    let hosts = &mut component.sealed.entry(item).or_default().0;
    hosts.insert(host, secret);
}

fn component(
    name: &Name,
    definition: &Definition,
    source: declaration::Source,
    hosts: Vec<Name>,
    values: BTreeMap<String, String>,
) -> Result<declaration::Component, Error> {
    if let Some(setting) = values.keys().find(|setting| setting::is_kernels(setting)) {
        return Err(Error::Settled {
            component: name.clone(),
            setting: setting.clone(),
        });
    }
    let mut imports = definition.world.imports.iter();
    if imports.any(|import| import.eq_ignore_version(&interface::http::HANDLER)) {
        return Err(Error::Handler(name.clone()));
    }
    Ok(declaration::Component {
        instance: declaration::Instance {
            source,
            world: definition.world.clone(),
            settings: values,
            memory: Some(definition.component.memory),
        },
        hosts,
        hostnames: Vec::new(),
        sealed: BTreeMap::new(),
        topics: definition.component.topics.clone(),
    })
}

/// Checks that a proxy serves the hostnames and the relay, and that none has another address.
fn networks(locket: &Locket, evaluations: &BTreeMap<&Name, &Evaluation>) -> Result<(), Error> {
    let served = served(locket, evaluations);
    if let Some(relay) = &locket.relay {
        let proxy = locket
            .proxy
            .as_ref()
            .and_then(|proxy| evaluations.get(proxy));
        if !proxy.is_some_and(|proxy| proxy.serve.contains_key(relay)) {
            return Err(Error::Unrelayed(relay.clone()));
        }
    }
    if locket.proxy.is_none()
        && let Some(&name) = served.first()
    {
        return Err(Error::Unproxied(name.clone()));
    }
    let mut hostnames = (evaluations.values()).flat_map(|evaluation| &evaluation.records);
    let addressed = |record: &Record| matches!(record.kind, Kind::A | Kind::Aaaa);
    let addressed =
        hostnames.find(|(name, records)| served.contains(name) && records.iter().any(addressed));
    match addressed {
        Some((name, _)) => Err(Error::Addressed(name.clone())),
        None => Ok(()),
    }
}

/// Gives [`PROXY`] the key of each certificate on its [`holders`](proxy::holders), and that of the ACME
/// account.
fn certify(declaration: &mut Declaration, table: &Table) {
    let mut keys = Vec::new();
    for name in table.names() {
        for host in proxy::holders(declaration, name) {
            let key = Secret::Key(format!("certificate {name}"));
            keys.push((proxy::certificate_key(name), host.clone(), key));
        }
    }
    if let Some(proxy) = &declaration.proxy {
        let key = Secret::Key("acme".to_owned());
        keys.push((proxy::ACCOUNT_KEY.to_owned(), proxy.clone(), key));
    }
    for (item, host, key) in keys {
        let component = declaration.components.get_mut(&PROXY);
        let component = component.expect("`proxy` is declared, as each of the release is");
        give(component, item, host, key);
    }
}
