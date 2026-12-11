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

#[cfg(test)]
mod tests {
    use proxy_header::ParseConfig;

    use super::*;

    fn address(text: &str) -> SocketAddr {
        text.parse().expect("an address")
    }

    #[test]
    fn the_header_carries_the_peer_the_address_reached_and_the_name() {
        let (peer, reached) = (address("192.0.2.7:51000"), address("198.51.100.1:22"));
        let encoded = header(peer, reached, "git.example.org").expect("a header");
        let (parsed, length) =
            ProxyHeader::parse(&encoded, ParseConfig::default()).expect("a PROXY header");
        assert_eq!(length, encoded.len());
        let proxied = parsed.proxied_address().expect("an address");
        assert_eq!((proxied.source, proxied.destination), (peer, reached));
        assert_eq!(parsed.authority(), Some("git.example.org"));
    }

    #[test]
    fn forwarded_names_the_peer_and_the_address_reached_both_families() {
        for (peer, reached) in [
            ("192.0.2.7:51000", "198.51.100.1:22"),
            ("[2001:db8::7]:51000", "[2001:db8::1]:443"),
        ] {
            let (peer, reached) = (address(peer), address(reached));
            assert_eq!(addresses(&forwarded(peer, reached)), Some((peer, reached)));
        }
        assert_eq!(
            forwarded(address("192.0.2.7:1"), address("198.51.100.1:2")),
            "for=\"192.0.2.7:1\";by=\"198.51.100.1:2\""
        );
        assert_eq!(addresses("for=unknown;by=\"198.51.100.1:2\""), None);
    }
}
