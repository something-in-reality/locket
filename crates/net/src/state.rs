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
