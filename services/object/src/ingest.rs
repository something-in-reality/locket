//! Ingest: after a build, every store path of a closure enters the blob
//! store as its NAR and becomes one `PathInfo`, and the sealed blobs the
//! host's `Deploy` names enter beside them. The metadata channel is the log,
//! and no registration protocol exists.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use iroh_blobs::api::Error as BlobsError;

use crate::error::{Error, Result};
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
/// Dropping it releases them, so an ingest that failed part way, or whose
/// records never reached the log, leaves nothing rooted and the sweep collects
/// the bytes on its own schedule. A persistent tag, by contrast, is an
/// unconditional GC root with no age and no expiry: written before the publish
/// it would outlive every abandoned build, invisible to a mark that can account
/// for neither the blob nor a record naming it.
#[derive(Debug, Default)]
pub struct Pins {
    held: Vec<TempTag>,
}

impl Pins {
    /// Roots every pinned blob: the records have landed, so each takes its
    /// persistent tag and the pins are released.
    ///
    /// # Errors
    ///
    /// [`Error::Blobs`] when the store does not take a
    /// tag.
    pub async fn persist(self, store: &Store) -> Result<()> {
        for pin in &self.held {
            let blob = pin.hash();
            store.blobs.tags().set(gc::root_tag(&blob), blob).await?;
        }
        Ok(())
    }
}

/// Ingests one sealed blob, pinned in `pins`, and returns its hash.
///
/// A sealed blob carries no narinfo and publishes no `PathInfo` of its own:
/// the `Deploy` naming its destination is the record, so the pin is what holds
/// the bytes until that Deploy is on the log.
///
/// # Errors
///
/// [`Error::Blobs`] when the store does not take the
/// bytes.
pub async fn sealed(store: &Store, pins: &mut Pins, bytes: Vec<u8>) -> Result<Hash> {
    let held = store.blobs.add_bytes(bytes).temp_tag().await?;
    let blob = held.hash();
    pins.held.push(held);
    Ok(blob)
}

/// Ingests `toplevel`'s closure, pinned in `pins`, and returns the whole
/// closure's path info.
///
/// One per store path, publishable as they are.
///
/// The narinfo is always the fresh `nix path-info` one, so a record states what
/// this store just read rather than what an earlier ingest recorded. What the
/// index buys is the dump: a store path's NAR is a function of the path, so a
/// blob this store already holds under the indexed ref is the same bytes.
///
/// # Panics
///
/// Panics if the index lock was poisoned by a panicking fold handler, or
/// outside a multi-threaded tokio runtime, whose blocking pool the two nix
/// queries run on.
///
/// # Errors
///
/// [`Error::Nix`] when a query refuses or prints something
/// this host does not read, [`Error::Record`] when a
/// path names no store hash, and [`Error::Blobs`] when
/// the store does not take a nar.
pub async fn closure(store: &Store, pins: &mut Pins, toplevel: &Path) -> Result<Vec<PathInfo>> {
    let paths = tokio::task::block_in_place(|| path_info(toplevel))?;
    let mut path_infos = Vec::new();
    for (path, info) in paths {
        let store_hash = index::store_hash(&path)
            .ok_or_else(|| Error::record(format!("`{path}` carries no store hash")))?;
        let indexed = store.index.read().expect("index lock").blob(&store_hash);
        let blob = match indexed {
            Some(blob)
                if store
                    .blobs
                    .blobs()
                    .has(blob)
                    .await
                    .map_err(BlobsError::from)? =>
            {
                pins.held.push(
                    store
                        .blobs
                        .tags()
                        .temp_tag(blob)
                        .await
                        .map_err(BlobsError::from)?,
                );
                blob
            }
            _ => {
                let nar = tokio::task::block_in_place(|| dump(&path))?;
                let held = store.blobs.add_bytes(nar).temp_tag().await?;
                let blob = held.hash();
                pins.held.push(held);
                blob
            }
        };
        path_infos.push(PathInfo {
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
            blob: blob.as_bytes().to_vec(),
            store_path: path,
        });
    }
    Ok(path_infos)
}

/// Returns the whole closure's narinfo fields in one query.
fn path_info(toplevel: &Path) -> Result<BTreeMap<String, Info>> {
    let out = Command::new("nix")
        .args(["path-info", "--recursive", "--json"])
        .arg(toplevel)
        .stderr(Stdio::inherit())
        .output()?;
    if !out.status.success() {
        return Err(Error::nix(format!(
            "`nix path-info` exited with {}",
            out.status
        )));
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Returns one path's NAR bytes, from the classic stable interface.
fn dump(path: &str) -> Result<Vec<u8>> {
    let out = Command::new("nix-store")
        .args(["--dump", path])
        .stderr(Stdio::inherit())
        .output()?;
    if !out.status.success() {
        return Err(Error::nix(format!(
            "`nix-store --dump {path}` exited with {}",
            out.status
        )));
    }
    Ok(out.stdout)
}

/// Returns the store path's base name.
fn base_name(path: &str) -> Result<String> {
    path.strip_prefix("/nix/store/")
        .map(str::to_string)
        .ok_or_else(|| Error::record(format!("`{path}` is not a /nix/store path")))
}
