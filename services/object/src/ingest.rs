//! Ingest: after a build, every store path of a closure enters the blob
//! store as its NAR and becomes one closure fact, and the sealed blobs the
//! host's `Deploy` names enter beside them. The metadata channel is the log,
//! and no registration protocol exists.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use iroh_blobs::Hash;
use iroh_blobs::api::TempTag;
use protocol::PathInfo;
use serde::Deserialize;

use crate::{Store, gc, index};

/// `nix path-info --json`'s per-path record: the narinfo fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    nar_hash: String,
    nar_size: u64,
    #[serde(default)]
    references: Vec<String>,
    #[serde(default)]
    signatures: Vec<String>,
    #[serde(default)]
    ca: Option<String>,
}

/// The blobs an ingest wrote or reused, pinned for as long as this value lives.
///
/// Dropping it releases them, so an ingest that failed part way, or whose facts
/// never reached the log, leaves nothing rooted and the sweep collects the
/// bytes on its own schedule. A persistent tag, by contrast, is an
/// unconditional GC root with no age and no expiry: written before the publish
/// it would outlive every abandoned build, invisible to a mark that can account
/// for neither the blob nor a fact naming it.
#[derive(Debug, Default)]
pub struct Pins {
    held: Vec<TempTag>,
}

impl Pins {
    /// Roots every pinned blob: the facts have landed, so each takes its
    /// persistent tag and the pins are released.
    pub async fn persist(self, store: &Store) -> Result<()> {
        for pin in &self.held {
            let blob = pin.hash();
            store
                .blobs
                .tags()
                .set(gc::root_tag(&blob), blob)
                .await
                .with_context(|| format!("rooting the ingested nar {blob}"))?;
        }
        Ok(())
    }
}

/// Ingests one sealed blob, pinned in `pins`, and returns its hash.
///
/// A sealed blob carries no narinfo and publishes no fact of its own: the
/// `Deploy` naming its destination is the fact, so the pin is what holds the
/// bytes until that Deploy is on the log.
pub async fn sealed(store: &Store, pins: &mut Pins, bytes: Vec<u8>) -> Result<Hash> {
    let held = store
        .blobs
        .add_bytes(bytes)
        .temp_tag()
        .await
        .context("ingesting a sealed blob")?;
    let blob = held.hash();
    pins.held.push(held);
    Ok(blob)
}

/// Ingests `toplevel`'s closure, pinned in `pins`, and returns the whole
/// closure's facts.
///
/// One per store path, publishable as they are.
///
/// The record is always the fresh `nix path-info` one, so a fact states what
/// this store just read rather than what an earlier ingest recorded. What the
/// index buys is the dump: a store path's NAR is a function of the path, so a
/// blob this store already holds under the indexed ref is the same bytes.
///
/// # Panics
///
/// Panics if the index lock was poisoned by a panicking fold handler, or
/// outside a multi-threaded tokio runtime, whose blocking pool the two nix
/// queries run on.
pub async fn closure(store: &Store, pins: &mut Pins, toplevel: &Path) -> Result<Vec<PathInfo>> {
    let paths = tokio::task::block_in_place(|| path_info(toplevel))?;
    let mut facts = Vec::new();
    for (path, info) in paths {
        let store_hash =
            index::store_hash(&path).with_context(|| format!("`{path}` carries no store hash"))?;
        let indexed = store
            .index
            .read()
            .expect("index lock")
            .info(&store_hash)
            .and_then(|fact| index::blob_ref(&fact.blob_hash).ok());
        let blob = match indexed {
            Some(blob) if store.blobs.blobs().has(blob).await? => {
                pins.held.push(
                    store
                        .blobs
                        .tags()
                        .temp_tag(blob)
                        .await
                        .with_context(|| format!("pinning the held nar of {path}"))?,
                );
                blob
            }
            _ => {
                let nar = tokio::task::block_in_place(|| dump(&path))?;
                let held = store
                    .blobs
                    .add_bytes(nar)
                    .temp_tag()
                    .await
                    .with_context(|| format!("ingesting the nar of {path}"))?;
                let blob = held.hash();
                pins.held.push(held);
                blob
            }
        };
        facts.push(PathInfo {
            store_hash,
            nar_hash: info.nar_hash,
            nar_size: info.nar_size,
            references: info
                .references
                .iter()
                .map(|r| base_name(r))
                .collect::<Result<_>>()?,
            signatures: info.signatures,
            ca: info.ca,
            blob_hash: blob.to_string(),
            store_path: path,
        });
    }
    Ok(facts)
}

/// Returns the whole closure's narinfo fields in one query.
fn path_info(toplevel: &Path) -> Result<BTreeMap<String, Info>> {
    let out = Command::new("nix")
        .args(["path-info", "--recursive", "--json"])
        .arg(toplevel)
        .stderr(Stdio::inherit())
        .output()
        .context("running nix path-info")?;
    if !out.status.success() {
        bail!("`nix path-info` exited with {}", out.status);
    }
    serde_json::from_slice(&out.stdout).context("parsing nix path-info output")
}

/// Returns one path's NAR bytes, from the classic stable interface.
fn dump(path: &str) -> Result<Vec<u8>> {
    let out = Command::new("nix-store")
        .args(["--dump", path])
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("running nix-store --dump {path}"))?;
    if !out.status.success() {
        bail!("`nix-store --dump {path}` exited with {}", out.status);
    }
    Ok(out.stdout)
}

/// Returns the store path's base name.
fn base_name(path: &str) -> Result<String> {
    path.strip_prefix("/nix/store/")
        .map(str::to_string)
        .with_context(|| format!("`{path}` is not a /nix/store path"))
}
