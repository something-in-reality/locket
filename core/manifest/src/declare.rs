//! The declaration computed from the files, nix's evaluation and the locket's keys.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Root, Seed};
use schema::controller::Look;
use schema::declaration::{self, Declaration, Made, NAMESPACE};
use schema::dns::{Kind, Record};
use schema::interface::builder::STORE;
use schema::interface::filesystem::PREOPENS;
use schema::interface::http::CLIENT;
use schema::proxy::{PROXY, Table};
use schema::resource::Resource;
use schema::{Event as _, Hostname, Name, Request as _, native};

use crate::keys::{HostKeys, Keys};
use crate::locket::BUILDER;
use crate::secrets::Use;
use crate::{Component, Error, Evaluation, Locket, Machine, Manifest, Printed, SecretFile};

/// The declaration of the files, and what a person should know of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub declaration: Declaration,
    /// The sealed files that no locket of the directory reads.
    pub unread: Vec<SecretFile>,
}

/// Checks that exactly one component answers each import. WASI's are the kernel's to answer, but for the HTTP
/// client, whose requests it hands to the component that exports it.
fn answered(components: &BTreeMap<Name, declaration::Component>) -> Result<(), Error> {
    let client = &CLIENT;
    let mut imports = components.iter().flat_map(|(name, component)| {
        let imports = component.world.imports.iter();
        let imports = imports.filter_map(|import| match import.namespace() {
            "wasi" => import.eq_ignore_version(client).then_some(client),
            _ => Some(import),
        });
        imports.map(move |import| (name, import))
    });
    match imports.find(|(_, import)| declaration::answering(components, import).is_none()) {
        Some((component, interface)) => Err(Error::Unanswered {
            component: component.clone(),
            interface: interface.clone(),
        }),
        None => Ok(()),
    }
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
            printed,
            seal,
        } = *self;
        let locket = &files.locket;
        locket.continues(before)?;
        let evaluations = evaluations(locket, printed);
        let (builder, database) = named(locket)?;
        let storage = locket.storage.clone().ok_or(Error::NoStorage)?;
        let uses = self.uses()?;
        let keys = Keys {
            locket,
            root,
            before,
            seal,
        };
        networks(printed, locket, &evaluations)?;
        let components = self.components(database)?;
        answered(&components)?;
        let hosts = hosts(&keys, printed)?;
        let signer = declaration::exporter(&components, builder, &STORE);
        let signer = signer.map_err(|source| Error::Unserved {
            host: builder.clone(),
            source: Box::new(source),
        })?;
        let mut declaration = Declaration {
            locket: locket.name.clone(),
            recipient: keys.recipient()?,
            serial: 1,
            hosts,
            database: Some(database.clone()),
            storage: Some(declaration::Storage {
                address: storage.address,
            }),
            builder: Some(declaration::Builder {
                host: builder.clone(),
                key: keys.builder(builder, signer)?,
            }),
            proxy: locket.proxy.clone(),
            relay: locket.relay.clone(),
            resources: BTreeMap::new(),
            components,
            losing: BTreeSet::new(),
        };
        let table = Table::of(&declaration)?;
        let resources = self.resources(&table.names())?;
        let made = resources.into_iter().map(|(provider, places)| {
            let versions = self.printed.hosts.iter();
            let versions = versions.filter_map(|(host, it)| {
                Some((host.clone(), it.components.get(&provider)?.clone()))
            });
            let versions = versions.collect();
            (provider, Made { versions, places })
        });
        declaration.resources = made.collect();
        credentials(&mut declaration, &keys)?;
        for Use {
            host,
            component,
            name,
            file,
        } in uses
        {
            let component = declaration.components.get_mut(&component);
            let component = component.expect("a component is declared on each host it runs on");
            let sealed = files.sealed[file].as_bytes().to_vec();
            give(component, name.to_owned(), host.clone(), sealed);
        }
        Ok(Declared {
            declaration,
            unread: self.unread(),
        })
    }

    fn components(&self, database: &Name) -> Result<BTreeMap<Name, declaration::Component>, Error> {
        let every: Vec<Name> = self.files.locket.hosts.keys().cloned().collect();
        let mut components = native::components(&every, database);
        for (name, component) in &self.printed.components {
            if components.contains_key(name) || *name == NAMESPACE {
                return Err(Error::Reserved(name.clone()));
            }
            components.insert(name.clone(), declared(name, component)?);
        }
        owned(&components)?;
        Ok(components)
    }
}

/// Checks that each topic is of one component, or one of locket's own, kept as locket does, and that each controller
/// has that of what it makes.
fn owned(components: &BTreeMap<Name, declaration::Component>) -> Result<(), Error> {
    let lockets = BTreeMap::from(declaration::retention());
    let mut defined = BTreeSet::new();
    for (name, component) in components {
        if component.world.exports(&Look::INTERFACE)
            && !component.topics.contains_key(&Resource::TOPIC)
        {
            return Err(Error::Silent {
                component: name.clone(),
                topic: Resource::TOPIC,
            });
        }
        for (topic, kept) in &component.topics {
            if topic.namespace() == NAMESPACE {
                if lockets.get(topic) == Some(kept) {
                    continue;
                }
                return Err(Error::Reserving {
                    component: name.clone(),
                    topic: topic.clone(),
                    kept: *kept,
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
    let named = [
        (&BUILDER, Some(builder)),
        (&native::DATABASE, Some(database)),
        (&PROXY, locket.proxy.as_ref()),
    ];
    let mut named = (named.into_iter()).filter_map(|(component, host)| Some((component, host?)));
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

/// Returns the hostnames of the components, and those that a module serves on a port.
fn served<'a>(
    printed: &'a Printed,
    evaluations: &BTreeMap<&'a Name, &'a Evaluation>,
) -> BTreeSet<&'a Hostname> {
    let components = printed.components.values();
    let components = components.flat_map(|component| component.hostnames.iter());
    components.chain(modules(evaluations)).collect()
}

fn hosts(keys: &Keys<'_>, printed: &Printed) -> Result<BTreeMap<Name, declaration::Host>, Error> {
    let hosts = keys.locket.hosts.iter().map(|(name, host)| {
        let evaluation = printed.hosts.get(name);
        if host.users.iter().any(|user| user.as_str() == "root") {
            return Err(Error::Root(name.clone()));
        }
        let HostKeys { id, recipient } = keys.host(name)?;
        let declared = declaration::Host {
            id,
            recipient,
            platform: host.platform,
            system: evaluation.map(|evaluation| evaluation.system.clone()),
            boots: evaluation.and_then(|evaluation| evaluation.boots.clone()),
            serve: evaluation
                .map(|evaluation| evaluation.serve.clone())
                .unwrap_or_default(),
            users: host.users.iter().cloned().collect(),
        };
        Ok((name.clone(), declared))
    });
    hosts.collect()
}

/// Gives the credential of each machine to the component that makes the machine.
fn credentials(declaration: &mut Declaration, keys: &Keys<'_>) -> Result<(), Error> {
    for (name, host) in &keys.locket.hosts {
        let Some(Machine {
            provider, place, ..
        }) = &host.machine
        else {
            continue;
        };
        let component = declaration.components.get_mut(provider);
        let component = component.expect("the provider of a machine is a component that is placed");
        // Of a provider whose places are hosts, only the one that makes the machine reads it.
        let on = component.hosts.iter().find(|host| host.as_str() == place);
        let on = on.map_or_else(|| component.hosts.clone(), |on| vec![on.clone()]);
        for on in on {
            let credential = keys.credential(name, provider, &on)?;
            give(component, declaration::credential(name), on, credential);
        }
    }
    Ok(())
}

fn give(component: &mut declaration::Component, item: String, host: Name, sealed: Vec<u8>) {
    let hosts = &mut component.sealed.entry(item).or_default().0;
    hosts.insert(host, sealed);
}

/// Returns `component` as a declaration lists it, without its secrets.
fn declared(name: &Name, component: &Component) -> Result<declaration::Component, Error> {
    let Component {
        hosts,
        hostnames,
        world,
        topics,
        zones: _,
        input: _,
    } = component;
    // Whichever host has a request answers it, and each has files of its own.
    if !hostnames.is_empty() && hosts.len() > 1 && world.imports(&PREOPENS) {
        return Err(Error::Several(name.clone()));
    }
    Ok(declaration::Component {
        world: world.clone(),
        hosts: hosts.clone(),
        hostnames: hostnames.clone(),
        sealed: BTreeMap::new(),
        topics: topics.clone(),
    })
}

/// Checks that a proxy serves the hostnames and the relay, and that none has another address.
fn networks(
    printed: &Printed,
    locket: &Locket,
    evaluations: &BTreeMap<&Name, &Evaluation>,
) -> Result<(), Error> {
    let served = served(printed, evaluations);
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
