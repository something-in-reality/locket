//! What the log says about web requests.

use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
};

use http::Uri;
use locket_core::{
    Address, App, AppName, Argument, Configuration, Connected, Credential, Declared, Event,
    HostName, Key, Log, Page, Position, PublicKey, Record, Service, Signed,
};

/// The hosts of an address, and what answers there.
pub(crate) struct Route {
    pub(crate) hosts: BTreeSet<HostName>,
    pub(crate) target: Target,
}

/// What answers web requests on a host.
#[derive(Clone)]
pub(crate) enum Target {
    App(AppName),
    /// A service of a module at a port of the loopback address.
    Port(u16),
}

/// The current events.
pub(crate) struct State {
    pub(crate) position: Position,
    number: u64,
    pub(crate) hosts: BTreeMap<HostName, PublicKey>,
    pub(crate) public: BTreeSet<HostName>,
    /// What answers web requests, by the addresses.
    routes: BTreeMap<String, Route>,
    pub(crate) connected: BTreeMap<HostName, Connected>,
    pub(crate) addresses: BTreeMap<HostName, Address>,
}

impl State {
    pub(crate) fn keys() -> [Key; 3] {
        [Key::of::<Signed<Configuration>>(""), Key::of::<Connected>(""), Key::of::<Address>("")]
    }

    pub(crate) async fn read(credential: &Credential, log: &impl Log) -> Self {
        let page = log.read(&Self::keys(), None).await;
        let mut state = Self {
            position: page.position,
            number: 0,
            hosts: BTreeMap::new(),
            public: BTreeSet::new(),
            routes: BTreeMap::new(),
            connected: BTreeMap::new(),
            addresses: BTreeMap::new(),
        };
        state.apply(credential, &page);
        state
    }

    pub(crate) fn apply(&mut self, credential: &Credential, page: &Page) {
        self.position = page.position;
        for event in &page.events {
            match event.key.type_name() {
                Connected::TYPE => set(&mut self.connected, event),
                Address::TYPE => set(&mut self.addresses, event),
                _ => self.configure(&credential.locket, event),
            }
        }
    }

    /// Replaces the configuration, if the new one is valid and this release can read it.
    fn configure(&mut self, locket: &PublicKey, event: &Event) {
        if let Some(new) = Configuration::accept(event, locket, self.number)
            && let Ok(Declared { apps, public, services }) = new.declared.decode()
        {
            self.number = new.number;
            self.hosts = new.hosts.into_iter().map(|(name, system)| (name, system.id)).collect();
            self.public = public;
            let apps = apps.into_iter().filter_map(|(name, App { hosts, mut arguments, .. })| {
                let Argument::Setting(address) = arguments.remove("address")? else { return None };
                Some((address, Route { hosts, target: Target::App(name) }))
            });
            let services = services.into_iter().map(|(address, Service { host, port })| {
                (address, Route { hosts: [host].into(), target: Target::Port(port) })
            });
            self.routes = apps.chain(services).collect();
        }
    }

    // r[proxy.match]
    /// Returns the route with the longest address that `url` begins with, in whole segments.
    pub(crate) fn find(&self, url: &Uri, with_private: bool) -> Option<&Route> {
        // r[proxy.private]
        if is_private(url) && !with_private {
            return None;
        }
        let url = format!("{}{}", url.host()?.to_ascii_lowercase(), url.path());
        let matching = self.routes.iter().filter(|(address, _)| {
            let rest = url.strip_prefix(address.trim_end_matches('/'));
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        matching.max_by_key(|(address, _)| address.len()).map(|(_, route)| route)
    }
}

/// Returns whether only the programs of a host can reach `url`.
pub(crate) fn is_private(url: &Uri) -> bool {
    let top = url.host().and_then(|host| host.rsplit('.').next());
    top.is_some_and(|top| top.eq_ignore_ascii_case("localhost"))
}

fn set<K: FromStr + Ord, T: Record>(values: &mut BTreeMap<K, T>, event: &Event) {
    if let (Ok(id), Ok(value)) = (event.key.id().parse(), event.decode()) {
        match value {
            Some(value) => drop(values.insert(id, value)),
            None => drop(values.remove(&id)),
        }
    }
}
