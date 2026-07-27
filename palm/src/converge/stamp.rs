//! Stamping: the generic image plus one host's medium is that host's birth
//! artifact. The image build leaves a fixed-width cmdline region padded with
//! a sentinel and says in `offsets.json` where it lies, so the rewrite moves
//! no byte and touches no filesystem.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use zeroize::Zeroizing;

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

/// The raw image inside a build's output — repart writes exactly one, beside
/// its own report.
pub fn raw(artifact: &Path) -> Result<std::path::PathBuf> {
    let mut found = std::fs::read_dir(artifact)
        .with_context(|| format!("reading {}", artifact.display()))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|x| x == "raw"));
    let raw = found
        .next()
        .with_context(|| format!("{} holds no raw image", artifact.display()))?;
    if found.next().is_some() {
        bail!("{} holds more than one raw image", artifact.display());
    }
    Ok(raw)
}

/// What a stamp spent: the medium's base64 word, the whole cmdline it landed
/// in, and the fixed region both had to fit.
#[derive(Debug)]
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

    // Everything is judged against the source, so a stamp that cannot be made
    // leaves nothing at `out` — an unstamped image there would boot and loop
    // for a medium it does not carry.
    let source = artifact.join(&offsets.image);
    let mut region = vec![0u8; offsets.cmdline_size];
    let mut image =
        std::fs::File::open(&source).with_context(|| format!("opening {}", source.display()))?;
    image
        .seek(SeekFrom::Start(offsets.cmdline_offset))
        .and_then(|_| image.read_exact(&mut region))
        .with_context(|| format!("reading the cmdline region of {}", source.display()))?;

    let region_text = std::str::from_utf8(&region).context("the cmdline region is not utf-8")?;
    let at = region_text.find(SENTINEL).with_context(|| {
        format!(
            "no sentinel at offset {} of {} — the cmdline region moved; rebuild the image",
            offsets.cmdline_offset, offsets.image
        )
    })?;

    let b64 = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(medium.encode()?));
    // The head is what the image booted with — init and the kernel params;
    // the sentinel and its padding are what the medium takes over.
    let stamped = Zeroizing::new(format!("{}{CMDLINE_KEY}{}", &region_text[..at], *b64));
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
    let mut bytes = Zeroizing::new(stamped.as_bytes().to_vec());
    bytes.resize(region.len(), b' ');

    std::fs::copy(&source, out)
        .with_context(|| format!("copying {} to {}", source.display(), out.display()))?;
    // The stamped bytes carry this host's identity key: the copy is one host's
    // to keep, not the world's to read.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restricting {}", out.display()))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(out)
        .with_context(|| format!("opening {}", out.display()))?;
    file.seek(SeekFrom::Start(offsets.cmdline_offset))
        .and_then(|_| file.write_all(&bytes))
        .and_then(|()| file.sync_all())
        .with_context(|| format!("stamping {}", out.display()))?;
    Ok(spent)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The width the image build reserves (`enroll.nix`).
    const REGION: usize = 1792;
    /// Where the fabricated cmdline lies in the fabricated image.
    const OFFSET: u64 = 4096;
    const IMAGE: &str = "012-image.raw";
    /// What the image booted with, as `enroll.nix` composes it.
    const HEAD: &str = "init=/nix/store/xxxx-nixos-system/init loglevel=4 ";

    fn medium() -> Medium {
        Medium {
            cluster: "dev".into(),
            host: "dev-3".into(),
            key: Zeroizing::new([7u8; 32]),
            relay: Some("default".into()),
            log: iroh_base::SecretKey::from_bytes(&[1u8; 32]).public(),
            holders: vec![iroh_base::SecretKey::from_bytes(&[2u8; 32]).public()],
        }
    }

    /// An artifact shaped like the image build's: `cmdline` at a fixed offset
    /// inside bytes that are nothing else's business, and `offsets.json`
    /// beside it.
    fn artifact(dir: &Path, cmdline: &str) {
        let mut image = vec![0xa5u8; OFFSET as usize];
        image.extend_from_slice(cmdline.as_bytes());
        image.extend_from_slice(&[0x5au8; 512]);
        std::fs::write(dir.join(IMAGE), &image).unwrap();
        std::fs::write(
            dir.join("offsets.json"),
            format!(
                r#"{{"image":"{IMAGE}","cmdline_offset":{OFFSET},"cmdline_size":{}}}"#,
                cmdline.len()
            ),
        )
        .unwrap();
    }

    /// The region the build leaves: the image's own words, the sentinel, then
    /// padding to the fixed width.
    fn region(head: &str, width: usize) -> String {
        let mut text = format!("{head}{SENTINEL}");
        text.push_str(&" ".repeat(width - text.len()));
        text
    }

    fn b64(medium: &Medium) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(medium.encode().unwrap())
    }

    #[test]
    fn a_store_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        artifact(dir.path(), &region(HEAD, REGION));
        let err = write(
            dir.path(),
            &medium(),
            Path::new("/nix/store/aaaa-012-image/012-image.raw"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("store path"), "{err}");
    }

    #[test]
    fn a_manifest_that_is_not_there_or_not_json_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        let err = write(dir.path(), &medium(), &out).unwrap_err().to_string();
        assert!(err.contains("reading"), "{err}");

        std::fs::write(dir.path().join("offsets.json"), "{ cmdline_offset: 4096").unwrap();
        let err = write(dir.path(), &medium(), &out).unwrap_err().to_string();
        assert!(err.contains("parsing"), "{err}");
    }

    /// A region that moved is a manifest that lies: refuse it, and leave no
    /// unstamped image behind to be written to a disk and booted.
    #[test]
    fn an_absent_sentinel_is_refused_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        let mut cmdline = HEAD.to_string();
        cmdline.push_str(&" ".repeat(REGION - HEAD.len()));
        artifact(dir.path(), &cmdline);

        let err = write(dir.path(), &medium(), &out).unwrap_err().to_string();
        assert!(err.contains("no sentinel"), "{err}");
        assert!(!out.exists(), "a refused stamp left {}", out.display());
    }

    #[test]
    fn a_region_too_small_for_the_medium_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        artifact(dir.path(), &region("", SENTINEL.len()));

        let err = write(dir.path(), &medium(), &out).unwrap_err().to_string();
        assert!(err.contains("the region is"), "{err}");
        assert!(!out.exists(), "a refused stamp left {}", out.display());
    }

    #[test]
    fn a_stamp_lands_in_the_region_and_pads_its_tail() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        artifact(dir.path(), &region(HEAD, REGION));

        let medium = medium();
        let spent = write(dir.path(), &medium, &out).unwrap();
        let want = format!("{HEAD}{CMDLINE_KEY}{}", b64(&medium));
        assert_eq!(spent.medium, b64(&medium).len());
        assert_eq!(spent.cmdline, want.len());
        assert_eq!(spent.region, REGION);

        let stamped = std::fs::read(&out).unwrap();
        let source = std::fs::read(dir.path().join(IMAGE)).unwrap();
        assert_eq!(stamped.len(), source.len());
        let at = OFFSET as usize;
        assert_eq!(stamped[..at], source[..at]);
        assert_eq!(stamped[at + REGION..], source[at + REGION..]);

        let landed = std::str::from_utf8(&stamped[at..at + REGION]).unwrap();
        assert_eq!(&landed[..want.len()], want);
        assert!(
            landed[want.len()..].bytes().all(|b| b == b' '),
            "the tail is not space-padded"
        );

        // The medium's key is in these bytes; nobody else's business.
        let mode = std::fs::metadata(&out).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");

        // The medium a newborn would read back out is the one stamped in.
        let word = landed
            .split_whitespace()
            .find_map(|w| w.strip_prefix(CMDLINE_KEY))
            .unwrap();
        use base64::Engine;
        let blob = base64::engine::general_purpose::STANDARD
            .decode(word)
            .unwrap();
        assert_eq!(Medium::decode(&blob).unwrap(), medium);
    }
}
