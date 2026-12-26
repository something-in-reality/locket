use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
};

use iroh::RelayUrl;
use locket_core::{
    Address, Configuration, Connected, Declared, Event, HostName, Key, Page, PublicKey, Record,
    Signed,
};

/// The port of the relay that a public host runs.
pub const RELAY: u16 = 3340;

/// The current configuration, and what the log says about the connections of the hosts.
#[derive(Clone, Debug, Default)]
pub struct State {
    /// The configuration and the event that contains it, if there is one.
    pub configuration: Option<(Event, Configuration)>,
    /// The declared state of the last configuration that this release can decode.
    pub declared: Declared,
    /// The hosts that are connected to the log host.
    pub connected: BTreeMap<HostName, Connected>,
    /// The addresses of the public hosts.
    pub addresses: BTreeMap<HostName, Address>,
}

impl State {
    pub(crate) fn keys() -> [Key; 3] {
        [Key::of::<Signed<Configuration>>(""), Key::of::<Connected>(""), Key::of::<Address>("")]
    }

    /// Applies the events of a page. A configuration that `locket` has not signed is not one.
    pub(crate) fn apply(&mut self, page: Page, locket: &PublicKey) {
        for event in page.events {
            match event.key.type_name() {
                Connected::TYPE => set(&mut self.connected, &event),
                Address::TYPE => set(&mut self.addresses, &event),
                _ => match Configuration::accept(&event, locket, self.number()) {
                    Some(new) => {
                        if let Ok(declared) = new.declared.decode() {
                            self.declared = declared;
                        }
                        self.configuration = Some((event, new));
                    }
                    None => {
                        tracing::warn!("the configuration at {} is not valid", event.position);
                    }
                },
            }
        }
    }

    /// Returns the number of the configuration, or 0 if there is none.
    #[must_use]
    pub fn number(&self) -> u64 {
        self.configuration.as_ref().map_or(0, |(_, configuration)| configuration.number)
    }

    /// Returns the endpoint ID of a host.
    #[must_use]
    pub fn id(&self, host: &HostName) -> Option<PublicKey> {
        Some(self.configuration.as_ref()?.1.hosts.get(host)?.id)
    }

    /// Returns the host with an endpoint ID.
    pub(crate) fn name(&self, id: PublicKey) -> Option<&HostName> {
        let mut hosts =
            self.configuration.iter().flat_map(|(_, configuration)| &configuration.hosts);
        hosts.find_map(|(name, system)| (system.id == id).then_some(name))
    }

    /// Returns the URLs of the relays of the public hosts whose addresses are known.
    pub(crate) fn relays(&self) -> Vec<RelayUrl> {
        let url = |host: &HostName| {
            let Address { ipv4, ipv6 } = self.addresses.get(host)?;
            let address = ipv4.as_ref().or(ipv6.as_ref())?.parse::<IpAddr>().ok()?;
            format!("http://{}", SocketAddr::new(address, RELAY)).parse().ok()
        };
        self.declared.public.iter().filter_map(url).collect()
    }
}

fn set<T: Record>(values: &mut BTreeMap<HostName, T>, event: &Event) {
    if let (Ok(host), Ok(value)) = (event.key.id().parse(), event.decode()) {
        match value {
            Some(value) => drop(values.insert(host, value)),
            None => drop(values.remove(&host)),
        }
    }
}

#[cfg(test)]
mod tests {
    use locket_core::{Author, Encoded, Position, SecretKey, System};

    use super::*;

    /// Returns the event that publishes a configuration with this number and public host.
    fn configuration(signer: &SecretKey, number: u64, declared: Encoded, host: &str) -> Event {
        let system = System {
            id: signer.public(),
            path: "/nix/store/system".into(),
            cached: Vec::new(),
            archives: Vec::new(),
            secrets: BTreeMap::new(),
        };
        let hosts = [(host.parse().unwrap(), system)].into();
        let configuration = Configuration { number, hosts, declared, commit: String::new() };
        event::<Signed<Configuration>>("", Some(&Signed::new(&configuration, signer)))
    }

    fn event<T: Record>(id: &str, value: Option<&T>) -> Event {
        Event {
            key: Key::of::<T>(id),
            value: value.map(Encoded::new),
            position: Position::default(),
            time: "2026-12-27T00:00:00Z".parse().unwrap(),
            author: Author::Locket,
        }
    }

    // r[key.authority]
    #[test]
    fn the_state_follows_the_valid_events() {
        let (locket, other) = (SecretKey::generate(), SecretKey::generate());
        let mut state = State::default();
        let mut apply = |event| {
            state.apply(
                Page { events: vec![event], position: Position::default() },
                &locket.public(),
            );
            let hosts = state.configuration.iter().flat_map(|(_, it)| it.hosts.keys());
            let relays = state.relays().iter().map(ToString::to_string).collect::<Vec<_>>();
            (hosts.map(HostName::to_string).collect::<String>(), relays, state.connected.len())
        };
        let public = |host: &str| {
            Encoded::new(&Declared {
                public: [host.parse().unwrap()].into(),
                ..Declared::default()
            })
        };
        let address = Address { ipv4: Some("192.0.2.1".into()), ipv6: None };
        let relay = || vec!["http://192.0.2.1:3340/".to_owned()];

        let first = configuration(&locket, 2, public("a"), "a");
        assert_eq!(apply(first), ("a".into(), vec![], 0));
        assert_eq!(apply(event("a", Some(&address))), ("a".into(), relay(), 0));
        assert_eq!(apply(event("b", Some(&Connected::Connected))), ("a".into(), relay(), 1));
        assert_eq!(apply(event::<Connected>("b", None)), ("a".into(), relay(), 0));

        // Neither a number that is not greater nor another key makes a configuration the current one.
        assert_eq!(apply(configuration(&locket, 2, public("b"), "b")), ("a".into(), relay(), 0));
        assert_eq!(apply(configuration(&other, 3, public("b"), "b")), ("a".into(), relay(), 0));
        // A release that can't decode the declared state keeps the last one, and has the new hosts.
        let unknown = Encoded::new(&u8::MAX);
        assert_eq!(apply(configuration(&locket, 3, unknown, "b")), ("b".into(), relay(), 0));
        assert_eq!(apply(configuration(&locket, 4, public("b"), "b")), ("b".into(), vec![], 0));
    }
}
