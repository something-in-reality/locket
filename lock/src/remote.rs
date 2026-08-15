//! The data repo over the network: the tip of its default branch, and a
//! revision's tree on disk. [`Remote::head`] lists refs and transfers no
//! objects, so a poll costs one round trip; [`Remote::fetch`] hands the
//! revision to the nix fetcher, which content-addresses the tree into the
//! store and yields the read-only clusters it holds.

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use gix::protocol::transport::client::blocking_io::connect;
use serde::Deserialize;

use crate::{Cluster, Rev};

/// The ref a remote's default branch is advertised under.
const HEAD: &str = "HEAD";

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
    /// The data repo at `url` — the value `[cluster] repo` states and the lock
    /// carries.
    pub fn new(url: impl Into<String>) -> Self {
        Remote { url: url.into() }
    }

    /// The url, as the declaration wrote it.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The tip of the remote's default branch. One `ls-refs` for one ref: the
    /// probe a builder repeats, transferring no objects.
    pub fn head(&self) -> Result<Rev> {
        let mut transport = connect::connect(self.url.as_str(), connect::Options::default())
            .with_context(|| {
                format!(
                    "cannot reach {}; a data repo is a git url this host dials — check \
                     `[cluster] repo` in cluster.toml and the network to it, then re-run",
                    self.url
                )
            })?;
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
        let refs = match handshake.refs {
            Some(refs) => refs,
            None => {
                let mut prefixes = gix::protocol::ls_refs::RefPrefixes::new();
                prefixes.extend([HEAD.into()]);
                gix::protocol::LsRefsCommand::new(
                    Some(prefixes),
                    &handshake.capabilities,
                    ("agent", Some(gix::protocol::agent(AGENT))),
                )
                .invoke_blocking(&mut transport, &mut gix::progress::Discard, false)
                .with_context(|| listing(&self.url))?
            }
        };

        refs.iter()
            .find_map(|advertised| match advertised.unpack() {
                (name, Some(object), _) if name == HEAD => Some(object.to_string()),
                _ => None,
            })
            .with_context(|| {
                format!(
                    "{} advertises no {HEAD}; a data repo is a repository with a commit on its \
                     default branch — push the branch, then re-run",
                    self.url
                )
            })?
            .parse()
    }

    /// Every cluster `rev` declares. The fetcher content-addresses the tree
    /// into the nix store, so the clusters are opened over bytes that cannot
    /// move under them.
    pub fn fetch(&self, rev: &Rev) -> Result<Vec<Cluster>> {
        Cluster::all(&self.prefetch(rev)?)
    }

    /// The revision's tree in the nix store.
    fn prefetch(&self, rev: &Rev) -> Result<PathBuf> {
        /// What `nix flake prefetch --json` prints of the tree it fetched.
        #[derive(Deserialize)]
        struct Prefetched {
            #[serde(rename = "storePath")]
            store_path: PathBuf,
        }

        let flakeref = format!("{GIT}{}?rev={rev}", self.url);
        let printed = nix(&["flake", "prefetch", "--json", &flakeref])?;
        let prefetched: Prefetched = serde_json::from_slice(&printed).with_context(|| {
            format!("reading what `nix flake prefetch --json {flakeref}` printed")
        })?;
        Ok(prefetched.store_path)
    }
}

/// The refusal a failed ref listing carries, in the one spelling both the
/// handshake and the `ls-refs` command report under.
fn listing(url: &str) -> String {
    format!(
        "cannot list the refs of {url}; a data repo is a git repository this host may read — \
         check `[cluster] repo` in cluster.toml and the credentials for it, then re-run"
    )
}

/// Run `nix` with `args` and return its stdout. The crate's one subprocess of
/// its own — gix runs `git credential fill` through its credential helper on an
/// authenticated remote.
fn nix(args: &[&str]) -> Result<Vec<u8>> {
    let printed = Command::new("nix")
        .args(args)
        .output()
        .context("running `nix`; the fetcher is nix — install nix, then re-run")?;
    if !printed.status.success() {
        bail!(
            "`nix {}` failed:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&printed.stderr).trim()
        );
    }
    Ok(printed.stdout)
}
