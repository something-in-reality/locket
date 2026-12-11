//! What a connection carried to a module's port says of where it came from: the PROXY protocol
//! version 2 header the module reads, and the `Forwarded` field (RFC 7239) of the `CONNECT`
//! that carries it from the edge to the module's host.

use std::net::SocketAddr;

use proxy_header::{ProxiedAddress, ProxyHeader, Tlv};

use crate::Error;

/// Returns the PROXY protocol version 2 header of a connection from `peer` that reached the edge
/// at `reached`, for the name `name` (`PP2_TYPE_AUTHORITY`).
///
/// # Errors
///
/// Returns [`Error::Connection`] where the two addresses are of two families.
pub(crate) fn header(peer: SocketAddr, reached: SocketAddr, name: &str) -> Result<Vec<u8>, Error> {
    let address = ProxiedAddress::stream(peer, reached);
    let header = ProxyHeader::with_tlvs(Some(address), [Tlv::Authority(name.into())]);
    let mut encoded = Vec::new();
    header
        .encode_v2(&mut encoded)
        .map_err(|error| Error::Connection(Box::new(error)))?;
    Ok(encoded)
}

/// Returns the `Forwarded` field of a connection from `peer` that reached the edge at
/// `reached`: `for="<peer>";by="<reached>"`.
pub(crate) fn forwarded(peer: SocketAddr, reached: SocketAddr) -> String {
    format!("for=\"{peer}\";by=\"{reached}\"")
}

/// Returns the addresses the `Forwarded` field `value` names as `for` and `by`, each an address
/// and a port; `None` where it names either otherwise.
pub(crate) fn addresses(value: &str) -> Option<(SocketAddr, SocketAddr)> {
    let element = value.split(',').next()?;
    let (mut peer, mut reached) = (None, None);
    for pair in element.split(';') {
        let (key, node) = pair.trim().split_once('=')?;
        let node = node.trim().trim_matches('"').parse().ok();
        match key.trim().to_ascii_lowercase().as_str() {
            "for" => peer = node,
            "by" => reached = node,
            _ => {}
        }
    }
    Some((peer?, reached?))
}
