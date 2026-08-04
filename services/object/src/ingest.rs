//! Ingest: after build and sign, every store path of a closure enters the
//! blob store as its NAR and becomes one closure fact. The metadata channel
//! is the log — no registration protocol exists.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use iroh_blobs::api::TempTag;
use protocol::PathInfo;
use serde::Deserialize;

use crate::{Store, gc, index};

/// `nix path-info --json`'s per-path record — the narinfo fields.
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

/// One ingest, whole: the closure's facts and the pins holding the blobs
/// those facts name. Nothing here is rooted yet — [`Pins::root`] is the
/// handoff, taken once the facts are on the log.
pub struct Ingested {
    pub facts: Vec<PathInfo>,
    pub pins: Pins,
}

/// The blobs an ingest wrote or reused, pinned for as long as this value
/// lives. Dropping it releases them, so an ingest that failed part way — or
/// whose facts never reached the log — leaves nothing rooted and the sweep
/// collects the bytes on its own schedule. A persistent tag, by contrast, is
/// an unconditional GC root with no age and no expiry: written before the
/// publish it would outlive every abandoned build, invisible to a mark that
/// can account for neither the blob nor a fact naming it.
#[derive(Default)]
pub struct Pins {
    held: Vec<TempTag>,
}

impl Pins {
    /// The facts have landed: every blob they name is a rooted ref now, so
    /// each takes its persistent tag and the pins are released.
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

/// Ingest `toplevel`'s closure and return the whole closure's facts — one
/// per store path, publishable as they are — with every blob they name
/// pinned until the caller publishes them.
///
/// The record is always the fresh `nix path-info` one: it carries the
/// signatures the sign step just wrote, and republishing an indexed fact
/// would freeze whoever signed the path first into the index — a builder
/// since decommissioned and dropped from `trusted-public-keys` makes every
/// host refuse the path, and no rebuild would fix it. What the index buys
/// is the dump: a store path's NAR is a function of the path, so a blob this
/// store already holds under the indexed ref is the same bytes.
pub async fn closure(store: &Store, toplevel: &Path) -> Result<Ingested> {
    let paths = tokio::task::block_in_place(|| path_info(toplevel))?;
    let mut facts = Vec::new();
    let mut pins = Pins::default();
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
    Ok(Ingested { facts, pins })
}

/// The whole closure's narinfo fields in one query.
fn path_info(toplevel: &Path) -> Result<BTreeMap<String, Info>> {
    let out = Command::new("nix")
        .args(["path-info", "--recursive", "--json"])
        .arg(toplevel)
        .stderr(Stdio::inherit())
        .output()
        .context("running nix path-info")?;
    if !out.status.success() {
        bail!("nix path-info exited with {}", out.status);
    }
    serde_json::from_slice(&out.stdout).context("parsing nix path-info output")
}

/// One path's NAR bytes, from the classic stable interface.
fn dump(path: &str) -> Result<Vec<u8>> {
    let out = Command::new("nix-store")
        .args(["--dump", path])
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("running nix-store --dump {path}"))?;
    if !out.status.success() {
        bail!("nix-store --dump {path} exited with {}", out.status);
    }
    Ok(out.stdout)
}

fn base_name(path: &str) -> Result<String> {
    path.strip_prefix("/nix/store/")
        .map(str::to_string)
        .with_context(|| format!("`{path}` is not a /nix/store path"))
}
