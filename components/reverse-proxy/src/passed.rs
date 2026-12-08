//! The names passed through: the setting [`PASS_THROUGH`], each line `name = host:port`.

use std::collections::BTreeMap;
use std::net::{AddrParseError, SocketAddr};

/// The setting that lists the names passed through, each on a line `name = host:port`: a
/// connection whose ClientHello names `name` is spliced, untouched, to the loopback address
/// `host:port`.
pub(crate) const PASS_THROUGH: &str = "pass-through";

/// Why a line of [`PASS_THROUGH`] is refused.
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
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (name, address) = line
                .split_once('=')
                .ok_or_else(|| InvalidLine::Form(line.into()))?;
            let (name, address) = (name.trim(), address.trim());
            if name.is_empty() {
                return Err(InvalidLine::Form(line.into()));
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
    fn reads_each_line() {
        let passed =
            passed("Git.example.org = 127.0.0.1:2222\n\n  mail.example.org=[::1]:993 \n").unwrap();
        assert_eq!(passed["git.example.org"], "127.0.0.1:2222".parse().unwrap());
        assert_eq!(passed["mail.example.org"], "[::1]:993".parse().unwrap());
        assert_eq!(passed.len(), 2);
    }

    #[test]
    fn refuses_a_line_of_another_form() {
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
    fn refuses_a_remote_address() {
        assert!(matches!(
            passed("a = 10.0.0.1:22"),
            Err(InvalidLine::Remote(_))
        ));
    }
}
