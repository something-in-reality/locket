//! What the log says about web requests.

use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
};

use http::Uri;
use locket_core::{
    Address, Configuration, Connected, Credential, Declared, Event, HostName, Key, Log, Page,
    Position, PublicKey, Record, Route, Signed, is_private,
};

/// The current events.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) position: Position,
    number: u64,
    pub(crate) hosts: BTreeMap<HostName, PublicKey>,
    pub(crate) public: BTreeSet<HostName>,
    routes: BTreeMap<String, Route>,
    pub(crate) connected: BTreeMap<HostName, Connected>,
    pub(crate) addresses: BTreeMap<HostName, Address>,
}

impl State {
    pub(crate) fn keys() -> [Key; 3] {
        [Key::of::<Signed<Configuration>>(""), Key::of::<Connected>(""), Key::of::<Address>("")]
    }

    pub(crate) async fn read(credential: &Credential, log: &impl Log) -> Self {
        let mut state = Self::default();
        state.apply(credential, &log.read(&Self::keys(), None).await);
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
            && let Ok(Declared { public, routes, .. }) = new.declared.decode()
        {
            self.number = new.number;
            self.hosts = new.hosts.into_iter().map(|(name, system)| (name, system.id)).collect();
            self.public = public;
            self.routes = routes;
        }
    }

    // r[proxy.match]
    /// Returns the route with the longest address that `url` begins with, in whole segments.
    pub(crate) fn find(&self, url: &Uri, with_private: bool) -> Option<&Route> {
        let host = url.host()?;
        // r[proxy.private]
        if is_private(host) && !with_private {
            return None;
        }
        let url = format!("{}{}", host.to_ascii_lowercase(), url.path());
        let matching = self.routes.iter().filter(|(address, _)| {
            let rest = url.strip_prefix(address.trim_end_matches('/'));
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        matching.max_by_key(|(address, _)| address.len()).map(|(_, route)| route)
    }

    /// Returns the domain names of the public addresses.
    pub(crate) fn names(&self) -> BTreeSet<String> {
        let names = self.routes.keys().filter_map(|address| address.split('/').next());
        names.filter(|name| !is_private(name)).map(str::to_ascii_lowercase).collect()
    }
}

fn set<K: FromStr + Ord, T: Record>(values: &mut BTreeMap<K, T>, event: &Event) {
    if let (Ok(id), Ok(value)) = (event.key.id().parse(), event.decode()) {
        match value {
            Some(value) => drop(values.insert(id, value)),
            None => drop(values.remove(&id)),
        }
    }
}
