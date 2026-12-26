//! What the log says about web requests.

use std::{collections::BTreeMap, str::FromStr};

use http::Uri;
use locket_core::{
    Address, App, AppName, Argument, Configuration, Connected, Credential, Declared, Event,
    HostName, Key, Log, Page, Position, PublicKey, Record, Signed,
};

/// The current events.
pub(crate) struct State {
    pub(crate) position: Position,
    number: u64,
    pub(crate) hosts: BTreeMap<HostName, PublicKey>,
    pub(crate) declared: Declared,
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
            declared: Declared::default(),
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

    // r[key.authority]
    /// Replaces the configuration, unless the new one has another signature or a lower number.
    fn configure(&mut self, locket: &PublicKey, event: &Event) {
        let signed = event.decode::<Signed<Configuration>>().ok().flatten();
        if let Some(new) = signed.and_then(|signed| signed.verify(locket).ok())
            && new.number >= self.number
            && let Ok(declared) = new.declared.decode()
        {
            self.number = new.number;
            self.hosts = new.hosts.into_iter().map(|(name, system)| (name, system.id)).collect();
            self.declared = declared;
        }
    }

    // r[proxy.match]
    /// Returns the app with the longest address that `url` begins with, in whole segments.
    pub(crate) fn find(&self, url: &Uri, with_private: bool) -> Option<(&AppName, &App)> {
        let host = url.host()?.to_ascii_lowercase();
        // r[proxy.private]
        if !with_private && host.rsplit('.').next() == Some("localhost") {
            return None;
        }
        let url = format!("{host}{}", url.path());
        let length = |app: &App| {
            let Some(Argument::Setting(address)) = app.arguments.get("address") else {
                return None;
            };
            let rest = url.strip_prefix(address.trim_end_matches('/'))?;
            (rest.is_empty() || rest.starts_with('/')).then_some(address.len())
        };
        let apps = self.declared.apps.iter().filter_map(|it| Some((length(it.1)?, it)));
        apps.max_by_key(|(length, _)| *length).map(|(_, app)| app)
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
