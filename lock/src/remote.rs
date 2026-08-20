//! The data repo over the network: the tip of its default branch, and a
//! revision's tree on disk. [`Remote::head`] lists refs and transfers no
//! objects, so a poll costs one round trip; [`Remote::fetch`] hands the
//! revision to the nix fetcher, which content-addresses the tree into the
//! store and yields the read-only clusters it holds.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use gix::protocol::transport::client::TransportWithoutIO;
use gix::protocol::transport::client::blocking_io::{connect, http};
use serde::Deserialize;

use crate::{Cluster, Rev};

/// The ref a remote's default branch is advertised under.
const HEAD: &str = "HEAD";

/// How long the connect to a git server waits.
const CONNECT: Duration = Duration::from_secs(10);

/// How long a ref listing waits for the server. One `ls-refs` is one small
/// round trip, so a request still unfinished here is a server that accepted
/// and stopped answering — and a builder's poll is due again shortly after.
const LISTING: Duration = Duration::from_secs(20);

/// How long a prefetch waits for nix. The fetcher clones the repository and
/// content-addresses the tree, so the bound is generous; what it refuses is a
/// git server that accepted and stopped answering, which would otherwise hold
/// the caller forever.
const PREFETCH: Duration = Duration::from_mins(10);

/// The agent belmont identifies itself to a git server as.
const AGENT: &str = concat!("belmont/", env!("CARGO_PKG_VERSION"));

/// The scheme the nix fetcher reads a git url under.
const GIT: &str = "git+";

/// A data repo, by url. Every read of a revision goes through one, and the
/// url is the whole of what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    url: String,
}

impl Remote {
    /// Returns the data repo at `url` — the value `[cluster] repo` states and
    /// the lock carries.
    ///
    /// # Examples
    ///
    /// ```
    /// use lock::Remote;
    ///
    /// let remote = Remote::new("https://github.com/012-dev/fixture.git");
    /// assert_eq!(remote.url(), "https://github.com/012-dev/fixture.git");
    /// ```
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Remote { url: url.into() }
    }

    /// Returns the url, as the declaration wrote it.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Returns the tip of the remote's default branch.
    ///
    /// One `ls-refs` for one ref: the probe a builder repeats, transferring no
    /// objects.
    pub fn head(&self) -> Result<Rev> {
        let mut transport = connect::connect(self.url.as_str(), connect::Options::default())
            .with_context(|| {
                format!(
                    "cannot reach {}; a data repo is a git url this host dials",
                    self.url
                )
            })?;
        transport
            .configure(&bounds())
            .map_err(|e| anyhow!("{e}"))
            .with_context(|| format!("bounding the ref listing of {}", self.url))?;
        let handshake = gix::protocol::handshake(
            &mut transport,
            gix::protocol::transport::Service::UploadPack,
            gix::protocol::credentials::builtin,
            Vec::new(),
            &mut gix::progress::Discard,
        )
        .with_context(|| listing(&self.url))?;

        // Version 1 advertises every ref in the handshake; version 2 asks for
        // the one ref wanted.
        let refs = if let Some(refs) = handshake.refs {
            refs
        } else {
            let mut prefixes = gix::protocol::ls_refs::RefPrefixes::new();
            prefixes.extend([HEAD.into()]);
            gix::protocol::LsRefsCommand::new(
                Some(prefixes),
                &handshake.capabilities,
                ("agent", Some(gix::protocol::agent(AGENT))),
            )
            .invoke_blocking(&mut transport, &mut gix::progress::Discard, false)
            .with_context(|| listing(&self.url))?
        };

        refs.iter()
            .find_map(|advertised| match advertised.unpack() {
                (name, Some(object), _) if name == HEAD => Some(object.to_string()),
                _ => None,
            })
            .with_context(|| {
                format!(
                    "{} advertises no {HEAD}; a data repo is a repository with a commit on its \
                     default branch",
                    self.url
                )
            })?
            .parse()
    }

    /// Fetches every cluster `rev` declares.
    ///
    /// The fetcher content-addresses the tree into the nix store, so the
    /// clusters are opened over bytes that cannot move under them.
    pub fn fetch(&self, rev: &Rev) -> Result<Vec<Cluster>> {
        Cluster::all(&self.prefetch(rev)?)
    }

    /// Fetches the revision's tree into the nix store.
    fn prefetch(&self, rev: &Rev) -> Result<PathBuf> {
        /// What `nix flake prefetch --json` prints of the tree it fetched.
        #[derive(Debug, Deserialize)]
        struct Prefetched {
            #[serde(rename = "storePath")]
            store_path: PathBuf,
        }

        let flakeref = format!("{GIT}{}?rev={rev}", self.url);
        let printed = nix(&["flake", "prefetch", "--json", &flakeref])
            .with_context(|| format!("fetching {flakeref} with `nix flake prefetch`"))?;
        let prefetched: Prefetched = serde_json::from_slice(&printed).with_context(|| {
            format!("reading what `nix flake prefetch --json {flakeref}` printed")
        })?;
        Ok(prefetched.store_path)
    }
}

/// Returns the bounds a ref listing runs under, as gix's own http options: the
/// connect, and a read that carries no bytes for the listing's whole window.
///
/// The reqwest backend this workspace compiles carries its request timeout
/// through [`http::Options::backend`] — gix documents it as reading none of the
/// shared options — and curl reads the shared pair. A transport that is not
/// http takes no options and answers `Ok`.
fn bounds() -> http::Options {
    http::Options {
        connect_timeout: Some(CONNECT),
        low_speed_limit_bytes_per_second: 1,
        low_speed_time_seconds: LISTING.as_secs(),
        backend: Some(Arc::new(Mutex::new(http::reqwest::Options {
            configure_request: Some(Box::new(|request| {
                *request.timeout_mut() = Some(LISTING);
                Ok(())
            })),
        }))),
        ..Default::default()
    }
}

/// Returns the refusal a failed ref listing carries, in the one spelling both
/// the handshake and the `ls-refs` command report under.
fn listing(url: &str) -> String {
    format!("cannot list the refs of {url}; a data repo is a git repository this host may read")
}

/// Runs `nix` with `args` under [`PREFETCH`] and returns its stdout.
///
/// The crate's one subprocess of its own — gix runs `git credential fill`
/// through its credential helper on an authenticated remote.
fn nix(args: &[&str]) -> Result<Vec<u8>> {
    proc::Command::new("nix")
        .args(args)
        .output_blocking(PREFETCH)
        .map_err(|e| match e {
            // Absence of the fetcher is a refusal of its own; every other is
            // nix's own words.
            proc::Error::Spawn { .. } => {
                anyhow::Error::new(e).context("the fetcher is nix, and this host holds none")
            }
            e @ (proc::Error::Exit { .. }
            | proc::Error::Io { .. }
            | proc::Error::Timeout { .. }) => anyhow::Error::new(e),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ref listing runs under belmont's own bounds rather than a backend's
    /// default: the connect, the low-speed window curl reads, and the request
    /// timeout carried to the reqwest backend.
    #[test]
    fn a_ref_listing_is_bounded() {
        let bounds = bounds();
        assert_eq!(bounds.connect_timeout, Some(CONNECT));
        assert_eq!(bounds.low_speed_time_seconds, LISTING.as_secs());
        assert!(bounds.low_speed_limit_bytes_per_second > 0);
        assert!(bounds.backend.is_some());
    }
}
