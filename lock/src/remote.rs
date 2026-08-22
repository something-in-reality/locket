//! The data repo over the network: the head of its default branch, and a
//! revision's tree on disk. [`Remote::head`] lists refs and transfers no
//! objects, so a poll costs one round trip; [`Remote::fetch`] hands the
//! revision to the nix fetcher, which content-addresses the tree into the
//! store and yields the read-only clusters it holds.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gix::protocol::transport::client::TransportWithoutIO;
use gix::protocol::transport::client::blocking_io::{connect, http};
use serde::Deserialize;

use crate::Cluster;
use crate::error::{Error, Result};
use protocol::Rev;

/// The ref a remote's default branch is advertised under.
const HEAD: &str = "HEAD";

/// How long the connect to a git server waits.
const CONNECT: Duration = Duration::from_secs(10);

/// How long a ref listing waits for the server.
///
/// One `ls-refs` is one small round trip, so a request still unfinished here is
/// a server that accepted and stopped answering, and a builder's poll is due
/// again shortly after.
const LISTING: Duration = Duration::from_secs(20);

/// How long a prefetch waits for nix.
///
/// The fetcher clones the repository and content-addresses the tree, so the
/// bound is generous; what it refuses is a git server that accepted and stopped
/// answering, which would otherwise hold the caller forever.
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
    /// Returns the data repo at `url`: the value `[cluster] repo` states and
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
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Returns the head of the remote's default branch.
    ///
    /// One `ls-refs` for one ref: the probe a builder repeats, transferring no
    /// objects.
    ///
    /// # Errors
    ///
    /// [`Error::Remote`] when the url does not dial, does not answer, or
    /// advertises no `HEAD`, and [`Error::Value`] when what it advertises is
    /// no revision.
    pub fn head(&self) -> Result<Rev> {
        let refused = |source: Box<dyn std::error::Error + Send + Sync>| Error::Remote {
            url: self.url.clone(),
            source,
        };
        let mut transport = connect::connect(self.url.as_str(), connect::Options::default())
            .map_err(|e| refused(Box::new(e)))?;
        transport.configure(&bounds()).map_err(&refused)?;
        let handshake = gix::protocol::handshake(
            &mut transport,
            gix::protocol::transport::Service::UploadPack,
            gix::protocol::credentials::builtin,
            Vec::new(),
            &mut gix::progress::Discard,
        )
        .map_err(|e| refused(Box::new(e)))?;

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
            .map_err(|e| refused(Box::new(e)))?
        };

        refs.iter()
            .find_map(|advertised| match advertised.unpack() {
                (name, Some(object), _) if name == HEAD => Some(object.to_string()),
                _ => None,
            })
            .ok_or_else(|| refused(format!("expected {HEAD}, found none").into()))?
            .parse()
            .map_err(Error::from)
    }

    /// Fetches every cluster `rev` declares.
    ///
    /// The fetcher content-addresses the tree into the nix store, so the
    /// clusters are opened over bytes that cannot move under them.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the fetcher does not run or refuses the revision,
    /// [`Error::Json`] when it prints something else, and whatever
    /// [`Cluster::all`] refuses with over the fetched tree.
    pub fn fetch(&self, rev: &Rev) -> Result<Vec<Cluster>> {
        Cluster::all(&self.prefetch(rev)?)
    }

    /// Fetches the revision's tree into the nix store.
    // TODO: this verb belongs in `belmont-nix` beside the others, held out
    // until the ruling on where a flake reference's revision lives: a
    // `FlakeRef` carrying one would put `lock::Rev` under a crate `lock`
    // depends on.
    fn prefetch(&self, rev: &Rev) -> Result<PathBuf> {
        /// What `nix flake prefetch --json` prints of the tree it fetched.
        #[derive(Debug, Deserialize)]
        struct Prefetched {
            #[serde(rename = "storePath")]
            store_path: PathBuf,
        }

        let flakeref = format!("{GIT}{}?rev={rev}", self.url);
        let printed = proc::Command::new("nix")
            .args(["flake", "prefetch", "--json", &flakeref])
            .output_blocking(PREFETCH)?;
        let prefetched: Prefetched = serde_json::from_slice(&printed)?;
        Ok(prefetched.store_path)
    }
}

/// Returns the bounds a ref listing runs under, as gix's own http options.
///
/// The connect, and a read that carries no bytes for the listing's whole
/// window.
///
/// The reqwest backend this workspace compiles carries its request timeout
/// through [`http::Options::backend`], which gix documents as reading none of
/// the shared options, and curl reads the shared pair. A transport that is not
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_listing_is_bounded() {
        let bounds = bounds();
        assert_eq!(bounds.connect_timeout, Some(CONNECT));
        assert_eq!(bounds.low_speed_time_seconds, LISTING.as_secs());
        assert!(bounds.low_speed_limit_bytes_per_second > 0);
        assert!(bounds.backend.is_some());
    }
}
