//! mDNS in networks that come and change after the start.

use std::{
    net::{IpAddr, UdpSocket},
    sync::{Mutex, PoisonError},
};

use futures::stream::BoxStream;
use iroh::{
    Endpoint,
    address_lookup::{
        AddressLookup, AddressLookupBuilder, AddressLookupBuilderError, EndpointData, Error, Item,
    },
};
use iroh_mdns_address_lookup::MdnsAddressLookup;
use locket_core::PublicKey;

#[derive(Debug)]
pub(crate) struct Builder;

impl AddressLookupBuilder for Builder {
    fn into_address_lookup(
        self,
        endpoint: &Endpoint,
    ) -> Result<impl AddressLookup, AddressLookupBuilderError> {
        let mdns = Mdns { id: endpoint.id(), current: Mutex::default() };
        mdns.service(None);
        Ok(mdns)
    }
}

/// The addresses of the machines in the local network.
///
/// A [`MdnsAddressLookup`] joins the multicast group once, on the interface to which the default
/// route leads at that time. This starts a new one when the default route leads elsewhere.
#[derive(Debug)]
struct Mdns {
    id: PublicKey,
    current: Mutex<Current>,
}

#[derive(Debug, Default)]
struct Current {
    service: Option<MdnsAddressLookup>,
    /// The address that this machine had in the network when the service started.
    address: Option<IpAddr>,
    /// What this machine publishes.
    data: Option<EndpointData>,
}

impl Mdns {
    /// Returns the service for the present network, which publishes `data` if there is new data.
    fn service(&self, data: Option<&EndpointData>) -> Option<MdnsAddressLookup> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        current.data = data.or(current.data.as_ref()).cloned();
        let address = address();
        if current.service.is_none() || address.is_some() && address != current.address {
            let service = MdnsAddressLookup::builder().build(self.id);
            let service = service.inspect_err(|error| tracing::warn!("mDNS: {error}"));
            (current.service, current.address) = (service.ok(), address);
        }
        let service = current.service.clone()?;
        current.data.iter().for_each(|data| service.publish(data));
        Some(service)
    }
}

impl AddressLookup for Mdns {
    fn publish(&self, data: &EndpointData) {
        self.service(Some(data));
    }

    fn resolve(&self, id: PublicKey) -> Option<BoxStream<'static, Result<Item, Error>>> {
        self.service(None)?.resolve(id)
    }
}

/// Returns the address from which this machine sends to the group of mDNS.
fn address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    // This sends nothing.
    socket.connect("224.0.0.251:5353").ok()?;
    Some(socket.local_addr().ok()?.ip())
}
