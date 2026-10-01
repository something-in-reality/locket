//! The verbs: what `nix`, `nix-store` and `nix-env` answer for. Each spells
//! the flags it runs under, takes parsed types and returns parsed types, so no
//! caller writes a nix flag and no caller reads a nix string.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use proc::{Item, Stream as Output};
use serde::Deserialize;
use tokio::sync::mpsc::Sender;

use crate::error::{Error, Result};
use crate::flake::FlakeRef;
use crate::hash::NixHash;
use crate::info::PathInfo;
use protocol::{Rev, StorePath};

/// The `path-info` document belmont reads.
///
/// Pinned rather than defaulted, twice over: format 2 moves the paths under an
/// `info` key, keys them by base name and answers `ca` as an object, and a
/// bare `--json` warns on every call that it will become an error.
const JSON_FORMAT: &str = "1";

/// How long a build may run.
///
/// A whole system from source, on an architecture the host emulates, is hours;
/// what this refuses is a build parked on the store's big collection lock or on
/// a substituter that accepted and stopped answering. A killed build is one
/// `Build` record and the builder's own backoff paces the next attempt.
const BUILD: Duration = Duration::from_hours(6);

/// How long a query of the local store may run.
///
/// [`path_info`], [`dump_db`], [`load_db`] and [`set_profile`] each read or
/// write nix's own database and answer at once; a wait past this is a nix
/// holding a lock, never work in progress.
const QUERY: Duration = Duration::from_mins(5);

/// How long a realise may run.
///
/// It substitutes whatever the store lacks, so the bound is a whole closure
/// over a slow wire.
const REALISE: Duration = Duration::from_hours(1);

/// How long a prefetch may run.
///
/// The fetcher clones the repository and content-addresses the tree, so the
/// bound is generous; what it refuses is a git server that accepted and
/// stopped answering.
const PREFETCH: Duration = Duration::from_mins(10);

/// How long a NAR dump may run.
///
/// The bytes of one store path off the local disk, held to the pace its
/// consumer reads them at: an image is gigabytes, and a store that stopped
/// answering ends the stream rather than the process.
const DUMP: Duration = Duration::from_hours(1);

/// How a build runs: the knobs nix takes, where it links what it realises, and
/// where the words go.
///
/// The default is nix's own settings, no link, and the words read only by the
/// refusal that carries them.
#[derive(Debug, Default)]
pub struct Options {
    jobs: Option<u32>,
    cores: Option<u32>,
    out_link: Option<PathBuf>,
    items: Option<Sender<Item>>,
}

impl Options {
    /// Runs at most `jobs` derivations at once, which is nix's `--max-jobs`.
    ///
    /// Unset, nix's own setting decides.
    #[must_use]
    pub fn jobs(mut self, jobs: u32) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// Gives each derivation `cores` cores, which is nix's `--cores`, where 0
    /// is the machine.
    ///
    /// Unset, nix's own setting decides.
    #[must_use]
    pub fn cores(mut self, cores: u32) -> Self {
        self.cores = Some(cores);
        self
    }

    /// Links what nix realises at `link`, which is nix's `--out-link`, so nix's
    /// own collector cannot take it.
    ///
    /// Unset, the build links nothing and roots nothing.
    #[must_use]
    pub fn out_link(mut self, link: impl Into<PathBuf>) -> Self {
        self.out_link = Some(link.into());
        self
    }

    /// Sends every item the run produces to `items` as it arrives.
    #[must_use]
    pub fn items(mut self, items: Sender<Item>) -> Self {
        self.items = Some(items);
        self
    }
}

/// Builds `expr` under `options` and returns the store path nix printed.
///
/// `--impure` because a belmont expression reads the data repo and the belmont
/// flake by path. The run is streamed, so every line nix writes reaches
/// [`Options::items`] while the build is still going.
///
/// # Errors
///
/// [`Error::Nix`] when nix does not run, exits nonzero or is still building
/// at [`BUILD`], [`Error::Answered`] when the run printed other than one store
/// path or no exit status at all, and [`Error::Value`] when what it printed is
/// no store path.
pub async fn build(expr: &str, options: &Options) -> Result<StorePath> {
    let mut command = proc::Command::new("nix", BUILD);
    command.args(["build", "--print-out-paths", "--impure"]);
    match &options.out_link {
        Some(link) => command.arg("--out-link").arg(link),
        None => command.arg("--no-link"),
    };
    if let Some(jobs) = options.jobs {
        command.args(["--max-jobs", &jobs.to_string()]);
    }
    if let Some(cores) = options.cores {
        command.args(["--cores", &cores.to_string()]);
    }
    command.arg("--expr").arg(expr);

    let mut run = command.stream()?;
    let mut printed = Vec::new();
    let mut words = Vec::new();
    let mut exit = None;
    while let Some(item) = run.next().await {
        let item = item?;
        match &item {
            Item::Line {
                stream: Output::Stdout,
                text,
            } => printed.push(text.clone()),
            // A sink is where a run's words live once it has one, so the
            // refusal collects them only where there is none: each line has
            // exactly one home.
            Item::Line {
                stream: Output::Stderr,
                text,
            } if options.items.is_none() => words.push(text.clone()),
            Item::Line { .. } => {}
            Item::Exit(status) => exit = Some(*status),
        }
        if let Some(items) = &options.items {
            items.send(item).await.ok();
        }
    }

    match exit {
        Some(status) if status.success() => (),
        // proc's own refusal: the command line it ran and the whole of what
        // the run wrote, in the one spelling every subprocess fails under.
        Some(status) => return Err(run.exited(status, words.join("\n").into_bytes()).into()),
        None => {
            return Err(Error::answered(
                "expected an exit status from `nix build`, found none",
            ));
        }
    }
    match printed.as_slice() {
        [path] => Ok(path.parse()?),
        paths => Err(Error::answered(format!(
            "expected one store path from `nix build`, found {}",
            paths.len()
        ))),
    }
}

/// What `nix flake prefetch` answers for a flake it fetched: where the tree landed, the tree's NAR
/// hash, and the revision a reference to a branch locked to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefetched {
    /// The store path the tree landed at.
    pub store_path: StorePath,
    /// The NAR hash of the tree, which `fetchTree` holds a pinned fetch to.
    pub hash: NixHash,
    /// What the reference locked to.
    pub locked: Locked,
}

/// The locked half of a prefetch: the revision a git or GitHub reference resolved to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Locked {
    /// The revision, which a reference with no revision of its own resolves to; a path flake has
    /// none.
    pub rev: Option<Rev>,
}

/// Fetches what `flake` names into the store and returns what nix answers for it: the store
/// path, the tree's NAR hash, and the revision it locked to.
///
/// The fetcher content-addresses the tree, so a caller reads the result over bytes that cannot
/// move under it.
///
/// # Errors
///
/// [`Error::Nix`] when nix does not run, cannot fetch the reference or is still fetching at
/// [`PREFETCH`], and [`Error::Json`] when it printed something else, including a store path, a
/// hash or a revision that does not parse.
pub async fn prefetch(flake: &FlakeRef) -> Result<Prefetched> {
    let printed = proc::Command::new("nix", PREFETCH)
        .args(["flake", "prefetch", "--json"])
        .arg(flake.to_string())
        .output()
        .await?;
    Ok(serde_json::from_slice(&printed)?)
}

/// Ensures `path` is in the local store, substituting when it is not.
///
/// nix queries its substituters for the fetch. Realising a path already in the
/// store costs nothing, so this replays.
///
/// # Errors
///
/// [`Error::Nix`] when nix does not run, cannot realise the path or is still
/// substituting at [`REALISE`].
pub async fn realise(path: &StorePath) -> Result<()> {
    proc::Command::new("nix-store", REALISE)
        .arg("--realise")
        .arg(path.to_string())
        .output()
        .await?;
    Ok(())
}

/// Returns what nix answers for every path in `path`'s closure, `path`
/// included.
///
/// One query answers both questions asked of a closure: which paths it reaches,
/// and what each one is.
///
/// # Errors
///
/// [`Error::Nix`] when nix does not run, cannot walk the closure or is still
/// answering at [`QUERY`], carrying nix's own words, [`Error::Json`] when it printed something else,
/// [`Error::Value`] when a field is not nix's spelling of one, and
/// [`Error::Answered`] naming a path nix answered nothing for.
pub async fn path_info(path: &StorePath) -> Result<BTreeMap<StorePath, PathInfo>> {
    let printed = proc::Command::new("nix", QUERY)
        .args(["path-info", "--recursive", "--json"])
        .args(["--json-format", JSON_FORMAT])
        .arg(path.to_string())
        .output()
        .await?;
    // The document declares every value nullable, so a null is refused naming
    // the path rather than as a serde message naming neither it nor nix.
    let answered: BTreeMap<StorePath, Option<PathInfo>> = serde_json::from_slice(&printed)?;
    answered
        .into_iter()
        .map(|(path, info)| match info {
            Some(info) => Ok((path, info)),
            None => Err(Error::answered(format!(
                "expected `nix path-info` to answer for {path}, found nothing"
            ))),
        })
        .collect()
}

/// Returns `path`'s NAR, as nix writes it.
///
/// The bytes are never whole in memory: the child writes them and the stream
/// hands them on chunk by chunk. A child that exits nonzero, or is still
/// dumping at [`DUMP`], ends the stream on an [`io::Error`] carrying the
/// [`proc::Error`] it refused with, so a truncated NAR is not a complete one:
/// a consumer that stops at the first error stores nothing.
///
/// The child is spawned here rather than on the stream's first poll, so this
/// is called from inside a tokio runtime.
///
/// # Errors
///
/// [`Error::Nix`] when nix does not start.
pub fn dump(
    path: &StorePath,
) -> Result<impl Stream<Item = io::Result<Bytes>> + Send + Sync + 'static> {
    let pipe = proc::Command::new("nix-store", DUMP)
        .arg("--dump")
        .arg(path.to_string())
        .pipe()?;
    Ok(futures_util::stream::unfold(pipe, |mut pipe| async move {
        let chunk = pipe.next().await?;
        Some((chunk.map_err(io::Error::other), pipe))
    }))
}

/// Returns the registration for `paths`, which `load_db` reads back.
///
/// # Errors
///
/// [`Error::Nix`] when nix does not run, exits nonzero or is still answering
/// at [`QUERY`].
pub async fn dump_db(paths: &[StorePath]) -> Result<Vec<u8>> {
    Ok(proc::Command::new("nix-store", QUERY)
        .arg("--dump-db")
        .args(paths.iter().map(StorePath::to_string))
        .output()
        .await?)
}

/// Registers the paths `registration` names, making a shipped store valid to
/// nix.
///
/// Additive: paths already registered stay registered, so replaying it costs
/// nothing.
///
/// # Errors
///
/// [`Error::Nix`] when nix does not run, does not take the registration or is
/// still loading it at [`QUERY`].
pub async fn load_db(registration: File) -> Result<()> {
    proc::Command::new("nix-store", QUERY)
        .arg("--load-db")
        .stdin(registration)
        .output()
        .await?;
    Ok(())
}

/// Points the profile at `profile` to `path`, adding a generation.
///
/// # Errors
///
/// [`Error::Nix`] when nix does not run, does not move the profile or is
/// still moving it at [`QUERY`].
pub async fn set_profile(profile: &Path, path: &StorePath) -> Result<()> {
    proc::Command::new("nix-env", QUERY)
        .arg("--profile")
        .arg(profile)
        .arg("--set")
        .arg(path.to_string())
        .output()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // `nix flake prefetch --json github:nix-systems/default`, as nix 2.34.8 printed it.
    const PRINTED: &str = r#"{"hash":"sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768=","locked":{"lastModified":1681028828,"owner":"nix-systems","repo":"default","rev":"da67096a3b9bf56a91d16901293e51ba5b49a27e","type":"github"},"original":{"owner":"nix-systems","repo":"default","type":"github"},"storePath":"/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source"}"#;

    #[test]
    fn prefetch_document_reads_as_nix_prints_it() {
        let prefetched: Prefetched = serde_json::from_str(PRINTED).expect("the document");
        assert_eq!(
            prefetched.store_path.to_string(),
            "/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source"
        );
        assert_eq!(
            prefetched.hash.to_string(),
            "sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768="
        );
        assert_eq!(
            prefetched.locked.rev.map(|rev| rev.to_string()).as_deref(),
            Some("da67096a3b9bf56a91d16901293e51ba5b49a27e")
        );
    }
}
