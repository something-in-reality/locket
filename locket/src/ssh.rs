//! `locket:ssh@1`: the remote shell.
//!
//! The native component [`NAME`] runs on every host and exports `locket:ssh/handler`; the
//! `locket` command imports `locket:ssh/client`. The package has no operation: the route of its
//! `client` to its `handler` admits a connection on [`ALPN`], which carries one OpenSSH session.

/// The native component that serves the remote shell.
pub const NAME: &str = crate::native::SSH;

/// The package, by name and major version.
pub const PACKAGE: &str = "locket:ssh@1";

/// The ALPN of a connection that carries a remote shell.
pub const ALPN: &[u8] = b"locket/ssh/1";
