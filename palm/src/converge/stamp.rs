//! Stamping: the generic image plus one host's medium is that host's birth
//! artifact. The image build leaves a fixed-width cmdline region padded with
//! a sentinel and says in `offsets.json` where it lies, so the rewrite moves
//! no byte and touches no filesystem.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::mesh::enroll::{CMDLINE_KEY, Medium};

/// The padding the image build fills the cmdline region with (`enroll.nix`).
/// Its presence is the proof the region is where the manifest says: a moved
/// region fails here rather than being silently patched.
const SENTINEL: &str = "012.pad=cmdline-region-6c1f9e2b";

/// The image build's manifest — where the rewriter reaches the cmdline in
/// the finished bytes. Only the fields the rewrite needs are read.
#[derive(Deserialize)]
struct Offsets {
    /// The raw image's file name inside the artifact.
    image: String,
    cmdline_offset: u64,
    cmdline_size: usize,
}

/// What a stamp spent: the medium's base64 word, the whole cmdline it landed
/// in, and the fixed region both had to fit.
pub struct Spent {
    pub medium: usize,
    pub cmdline: usize,
    pub region: usize,
}

/// Write `medium` into a copy of `artifact`'s image at `out`.
pub fn write(artifact: &Path, medium: &Medium, out: &Path) -> Result<Spent> {
    use base64::Engine;
    if out.starts_with("/nix/store") {
        bail!(
            "{} is a store path — a stamped image is one host's, and the store's bytes are every host's",
            out.display()
        );
    }
    let manifest = artifact.join("offsets.json");
    let offsets: Offsets = serde_json::from_str(
        &std::fs::read_to_string(&manifest)
            .with_context(|| format!("reading {}", manifest.display()))?,
    )
    .with_context(|| format!("parsing {}", manifest.display()))?;

    // Never over the store path: the stamped image is the operator's file.
    let source = artifact.join(&offsets.image);
    std::fs::copy(&source, out)
        .with_context(|| format!("copying {} to {}", source.display(), out.display()))?;
    // The store's bytes are read-only; the copy is ours to write.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o644))
        .with_context(|| format!("making {} writable", out.display()))?;

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(out)
        .with_context(|| format!("opening {}", out.display()))?;
    let mut region = vec![0u8; offsets.cmdline_size];
    file.seek(SeekFrom::Start(offsets.cmdline_offset))
        .and_then(|_| file.read_exact(&mut region))
        .with_context(|| format!("reading the cmdline region of {}", out.display()))?;

    let region_text = std::str::from_utf8(&region).context("the cmdline region is not utf-8")?;
    let at = region_text.find(SENTINEL).with_context(|| {
        format!(
            "no sentinel at offset {} of {} — the cmdline region moved; rebuild the image",
            offsets.cmdline_offset, offsets.image
        )
    })?;

    let b64 = base64::engine::general_purpose::STANDARD.encode(medium.encode()?);
    // The head is what the image booted with — init and the kernel params;
    // the sentinel and its padding are what the medium takes over.
    let stamped = format!("{}{CMDLINE_KEY}{b64}", &region_text[..at]);
    if stamped.len() > region.len() {
        bail!(
            "the stamped cmdline is {} bytes; the region is {}",
            stamped.len(),
            region.len()
        );
    }
    let spent = Spent {
        medium: b64.len(),
        cmdline: stamped.len(),
        region: region.len(),
    };
    let mut bytes = stamped.into_bytes();
    bytes.resize(region.len(), b' ');
    file.seek(SeekFrom::Start(offsets.cmdline_offset))
        .and_then(|_| file.write_all(&bytes))
        .and_then(|()| file.sync_all())
        .with_context(|| format!("stamping {}", out.display()))?;
    Ok(spent)
}
