//! The binary cache `nix-cache` serves on a host, and the arguments under which nix publishes to
//! it and substitutes from it.
//!
//! The cache keeps each NAR as nix made it (`compression=none`) and signs nothing: nix substitutes
//! from it as a trusted substituter (`trusted=1`), which root, or a user the daemon trusts, may
//! name. nix remembers whether a cache holds a path; both periods it remembers for are 0, so nix
//! never acts on a narinfo the cache has removed.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;

use locket::schema::nix::StorePath;

use crate::Error;

/// The setting that holds the cache's port on loopback: the port `nix-cache` listens on, and the
/// one each nix component reaches it at.
pub const PORT: &str = "port";

/// The options under which nix asks the cache afresh for every narinfo.
const UNREMEMBERED: [&str; 6] = [
    "--option",
    "narinfo-cache-positive-ttl",
    "0",
    "--option",
    "narinfo-cache-negative-ttl",
    "0",
];

/// The binary cache of a host: `nix-cache`, on a port of loopback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cache {
    port: u16,
}

impl Cache {
    /// Returns the cache on `port`.
    pub const fn new(port: u16) -> Cache {
        Cache { port }
    }

    /// Returns the address it listens on: `127.0.0.1:<port>`.
    pub const fn address(self) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port)
    }

    /// Returns its URL: `http://127.0.0.1:<port>`.
    pub fn url(self) -> String {
        format!("http://{}", self.address())
    }

    /// Returns the arguments of `nix` that copy `paths`, each with its closure, to the cache, each
    /// NAR as nix makes it.
    pub fn publish<'a>(self, paths: impl IntoIterator<Item = &'a StorePath>) -> Vec<String> {
        let to = format!("{}?compression=none", self.url());
        let head = ["copy", "--to", &to].into_iter().chain(UNREMEMBERED);
        let head = head.map(str::to_owned);
        head.chain(paths.into_iter().map(ToString::to_string))
            .collect()
    }

    /// Returns the options under which a command of `nix` substitutes from the cache, and from no
    /// other.
    pub fn substitute(self) -> Vec<String> {
        self.trusted("--substituters")
    }

    /// Returns the options under which a command of `nix` substitutes from the cache and from the
    /// substituters nix's configuration states.
    pub fn substitute_extra(self) -> Vec<String> {
        self.trusted("--extra-substituters")
    }

    /// Returns `option` naming the cache as a trusted substituter that is asked afresh.
    fn trusted(self, option: &str) -> Vec<String> {
        let from = format!("{}?trusted=1", self.url());
        let options = [option, &from].into_iter().chain(UNREMEMBERED);
        options.map(str::to_owned).collect()
    }
}

impl FromStr for Cache {
    type Err = Error;

    /// Parses the cache's port, as its setting [`PORT`] holds it.
    fn from_str(s: &str) -> Result<Cache, Error> {
        let port = s.parse().map_err(|_| Error::Invalid {
            what: "port",
            value: s.to_owned(),
        })?;
        Ok(Cache::new(port))
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn the_cache_is_a_port_of_loopback() {
        let cache: Cache = "5000".parse().expect("a port");
        assert_eq!(cache.address().to_string(), "127.0.0.1:5000");
        assert_eq!(cache.url(), "http://127.0.0.1:5000");
        for invalid in ["", "port", "70000"] {
            assert!(
                matches!(invalid.parse::<Cache>(), Err(Error::Invalid { .. })),
                "{invalid}"
            );
        }
    }

    #[test]
    fn nix_publishes_each_nar_uncompressed_and_asks_the_cache_afresh() {
        let paths = [
            StorePath("/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b".into()),
            StorePath("/nix/store/rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a".into()),
        ];
        expect![[r#"
            [
                "copy",
                "--to",
                "http://127.0.0.1:5000?compression=none",
                "--option",
                "narinfo-cache-positive-ttl",
                "0",
                "--option",
                "narinfo-cache-negative-ttl",
                "0",
                "/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b",
                "/nix/store/rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a",
            ]
        "#]]
        .assert_debug_eq(&Cache::new(5000).publish(&paths));
    }

    #[test]
    fn nix_substitutes_from_the_cache_alone_as_a_trusted_substituter_and_asks_it_afresh() {
        expect![[r#"
            [
                "--substituters",
                "http://127.0.0.1:5000?trusted=1",
                "--option",
                "narinfo-cache-positive-ttl",
                "0",
                "--option",
                "narinfo-cache-negative-ttl",
                "0",
            ]
        "#]]
        .assert_debug_eq(&Cache::new(5000).substitute());
    }

    #[test]
    fn nix_substitutes_from_the_cache_beside_the_substituters_its_configuration_states() {
        expect![[r#"
            [
                "--extra-substituters",
                "http://127.0.0.1:5000?trusted=1",
                "--option",
                "narinfo-cache-positive-ttl",
                "0",
                "--option",
                "narinfo-cache-negative-ttl",
                "0",
            ]
        "#]]
        .assert_debug_eq(&Cache::new(5000).substitute_extra());
    }
}
