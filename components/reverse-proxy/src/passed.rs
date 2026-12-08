//! The names passed through: the setting [`PASS_THROUGH`](crate::PASS_THROUGH), each line
//! `name = host:port`.

use std::collections::BTreeMap;
use std::net::{AddrParseError, SocketAddr};

/// Why a line of [`PASS_THROUGH`](crate::PASS_THROUGH) is refused.
#[derive(Debug, thiserror::Error)]
pub(crate) enum InvalidLine {
    /// The line is not `name = host:port`.
    #[error("`{0}` is not `name = host:port`")]
    Form(String),
    /// The address is not an IP address and port.
    #[error("invalid address `{address}`")]
    Address {
        /// The address.
        address: String,
        /// Why it is refused.
        #[source]
        source: AddrParseError,
    },
    /// The address is not a loopback address.
    #[error("`{0}` is not a loopback address")]
    Remote(SocketAddr),
}

/// Returns the names the setting `value` passes through, in lowercase, with the address of each.
///
/// # Errors
///
/// Returns [`InvalidLine`] for the first line that is not `name = host:port` with a loopback
/// `host`.
pub(crate) fn passed(value: &str) -> Result<BTreeMap<String, SocketAddr>, InvalidLine> {
    let lines = value.lines().map(str::trim).filter(|line| !line.is_empty());
    lines
        .map(|line| {
            let form = || InvalidLine::Form(line.into());
            let (name, address) = line.split_once('=').ok_or_else(form)?;
            let (name, address) = (name.trim(), address.trim());
            if name.is_empty() {
                return Err(form());
            }
            let address: SocketAddr = address.parse().map_err(|source| InvalidLine::Address {
                address: address.into(),
                source,
            })?;
            if !address.ip().is_loopback() {
                return Err(InvalidLine::Remote(address));
            }
            Ok((name.to_ascii_lowercase(), address))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_line_names_a_name_and_its_loopback_address() {
        let passed = passed("Git.example.org = 127.0.0.1:2222\n\n  mail.example.org=[::1]:993 \n")
            .expect("two lines");
        assert_eq!(
            passed["git.example.org"],
            "127.0.0.1:2222".parse().expect("an address")
        );
        assert_eq!(
            passed["mail.example.org"],
            "[::1]:993".parse().expect("an address")
        );
        assert_eq!(passed.len(), 2);
    }

    #[test]
    fn a_line_of_another_form_is_refused() {
        assert!(matches!(
            passed("git.example.org"),
            Err(InvalidLine::Form(_))
        ));
        assert!(matches!(passed("= 127.0.0.1:1"), Err(InvalidLine::Form(_))));
        assert!(matches!(
            passed("a = localhost:1"),
            Err(InvalidLine::Address { .. })
        ));
    }

    #[test]
    fn a_remote_address_is_refused() {
        assert!(matches!(
            passed("a = 10.0.0.1:22"),
            Err(InvalidLine::Remote(_))
        ));
    }
}
