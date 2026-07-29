//! Ingest: after build and sign, every store path of a closure enters the
//! blob store as its NAR and becomes one closure fact. The metadata channel
//! is the log — no registration protocol exists.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use iroh_blobs::Hash;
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

/// Ingest `toplevel`'s closure and return the whole closure's facts — one
/// per store path, publishable as they are. A path the index already
/// carries whose blob this store already holds keeps its indexed fact and
/// is spared the dump alone: re-publication is idempotent by store hash,
/// and refreshing a still-unrooted path's fact is what keeps it inside the
/// grace window while a rebuild is in flight.
pub async fn closure(store: &Store, toplevel: &Path) -> Result<Vec<PathInfo>> {
    let paths = tokio::task::block_in_place(|| path_info(toplevel))?;
    let mut facts = Vec::new();
    for (path, info) in paths {
        let store_hash =
            index::store_hash(&path).with_context(|| format!("`{path}` carries no store hash"))?;
        let known = store
            .index
            .read()
            .expect("index lock")
            .info(&store_hash)
            .cloned();
        if let Some(fact) = known {
            let blob = Hash::from_str(&fact.blob_hash)
                .map_err(|e| anyhow::anyhow!("indexed blob ref for {path}: {e}"))?;
            if store.blobs.blobs().has(blob).await? {
                facts.push(fact);
                continue;
            }
        }
        let nar = tokio::task::block_in_place(|| dump(&path))?;
        // Persistent, not temporary. A sweep reads its roots only after the
        // protect callback returns, and that callback's replay was taken
        // before these facts existed — so between here and the publish below
        // a tag is the only thing that says these bytes are wanted. The temp
        // tag holds the gap until the persistent one is written.
        let held = store
            .blobs
            .add_bytes(nar)
            .temp_tag()
            .await
            .with_context(|| format!("ingesting the nar of {path}"))?;
        let blob = held.hash();
        store
            .blobs
            .tags()
            .set(gc::root_tag(&blob), blob)
            .await
            .with_context(|| format!("tagging the nar of {path}"))?;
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
