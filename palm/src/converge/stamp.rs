//! Stamping: the generic image plus one host's medium is that host's birth
//! artifact. The bytes say where the cmdline is — the image's own
//! `init=<toplevel>/init` lies in the region and nowhere else — so the
//! rewrite moves no byte and touches no filesystem.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use zeroize::Zeroizing;

use crate::mesh::enroll::{CMDLINE_KEY, Medium};

/// How far the region may run. ukify pads `.cmdline` with spaces and the next
/// PE section is zero-padded, so the printable run ends it — but a ukify that
/// one day pads differently must fail here rather than read the disk away.
const CAP: usize = 8 << 10;

/// How much of the image is read at a time while searching for the marker.
const CHUNK: usize = 8 << 20;

/// The cmdline region of an image or of the disk it was written to: where it
/// lies and what it currently says.
#[derive(Debug)]
pub struct Region {
    pub at: u64,
    pub text: String,
}

impl Region {
    /// The image's own words — everything up to the padding the medium takes
    /// over.
    pub fn head(&self) -> &str {
        match self.text.find(CMDLINE_KEY) {
            Some(at) => self.text[..at].trim_end(),
            None => self.text.trim_end(),
        }
    }

    /// `text` as the region's own bytes: padded back to its width, so a patch
    /// moves no byte of what surrounds it.
    pub fn pad(&self, text: &str) -> Result<Zeroizing<Vec<u8>>> {
        if text.len() > self.text.len() {
            bail!(
                "the cmdline is {} bytes; the region is {}",
                text.len(),
                self.text.len()
            );
        }
        let mut bytes = Zeroizing::new(text.as_bytes().to_vec());
        bytes.resize(self.text.len(), b' ');
        Ok(bytes)
    }

    /// Write the region's bytes into `path` at the offset they were found at.
    pub fn patch(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.seek(SeekFrom::Start(self.at))
            .and_then(|_| file.write_all(bytes))
            .and_then(|()| file.sync_all())
            .with_context(|| format!("writing the cmdline region of {}", path.display()))
    }
}

/// The raw image inside a build's output — repart writes exactly one, beside
/// its own report.
pub(crate) fn raw(artifact: &Path) -> Result<PathBuf> {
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

/// Find the cmdline region of `path` — a raw image, or the UKI a machine was
/// born from. `toplevel` is the system the image boots, and
/// `init=<toplevel>/init` is the one string that lies in the region and
/// nowhere else in those bytes: more than one hit is corruption, not
/// ambiguity, and is refused rather than patched.
pub fn region(path: &Path, toplevel: &Path) -> Result<Region> {
    let marker = format!("init={}/init", toplevel.display());
    let mut file =
        std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;

    // One pass in overlapping windows: the image is gigabytes and the needle
    // is bytes, so nothing but the window is ever resident.
    let mut hits: Vec<u64> = Vec::new();
    let mut window = vec![0u8; CHUNK + marker.len() - 1];
    let mut base = 0u64;
    let mut carry = 0usize;
    loop {
        let read = read_upto(&mut file, &mut window[carry..])
            .with_context(|| format!("searching {}", path.display()))?;
        let filled = carry + read;
        for at in memchr::memmem::find_iter(&window[..filled], marker.as_bytes()) {
            hits.push(base + at as u64);
        }
        if read == 0 {
            break;
        }
        // Keep the tail a needle could straddle, and account for it in the
        // offsets of the next window.
        carry = (marker.len() - 1).min(filled);
        window.copy_within(filled - carry..filled, 0);
        base += (filled - carry) as u64;
    }
    let [at] = hits[..] else {
        bail!(
            "`{marker}` lies in {} {} times, not once",
            path.display(),
            hits.len()
        );
    };

    // The region runs from the marker while the bytes stay printable: ukify
    // pads `.cmdline` with spaces and the next PE section is zero-padded.
    let mut tail = vec![0u8; CAP];
    file.seek(SeekFrom::Start(at))
        .context("seeking to the cmdline region")?;
    let read = read_upto(&mut file, &mut tail).context("reading the cmdline region")?;
    let width = tail[..read]
        .iter()
        .position(|b| !b.is_ascii_graphic() && *b != b' ')
        .with_context(|| {
            format!(
                "the cmdline region of {} runs past {CAP} bytes",
                path.display()
            )
        })?;
    let text = String::from_utf8(tail[..width].to_vec()).expect("printable ascii is utf-8");
    Ok(Region { at, text })
}

/// What a stamp spent: the medium's base64 word, the whole cmdline it landed
/// in, and the fixed region both had to fit.
#[derive(Debug)]
pub struct Spent {
    pub medium: usize,
    pub cmdline: usize,
    pub region: usize,
}

/// Write `medium` into a copy of `image` at `out`. `toplevel` is the system
/// `image` boots — how the region announces itself.
pub fn write(image: &Path, toplevel: &Path, medium: &Medium, out: &Path) -> Result<Spent> {
    use base64::Engine;
    if out.starts_with("/nix/store") {
        bail!(
            "{} is a store path — a stamped image is one host's, and the store's bytes are every host's",
            out.display()
        );
    }
    // Everything is judged against the source, so a stamp that cannot be made
    // leaves nothing at `out` — an unstamped image there would boot and loop
    // for a medium it does not carry.
    let region = region(image, toplevel)?;
    if region.text.contains(CMDLINE_KEY) {
        bail!(
            "{} is already stamped — a birth image is one host's, and this one is spoken for",
            image.display()
        );
    }

    let b64 = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(medium.encode()?));
    let stamped = Zeroizing::new(format!("{} {CMDLINE_KEY}{}", region.head(), *b64));
    let bytes = region.pad(&stamped)?;
    let spent = Spent {
        medium: b64.len(),
        cmdline: stamped.len(),
        region: region.text.len(),
    };

    std::fs::copy(image, out)
        .with_context(|| format!("copying {} to {}", image.display(), out.display()))?;
    // The stamped bytes carry this host's identity key: the copy is one host's
    // to keep, not the world's to read.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restricting {}", out.display()))?;
    region.patch(out, &bytes)?;
    Ok(spent)
}

/// Read until `buf` is full or the file ends; `File::read` may stop short of
/// either.
fn read_upto(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The width the image build reserves (`substrate/image.nix`).
    const REGION: usize = 1792;
    /// Where the fabricated cmdline lies in the fabricated image.
    const OFFSET: usize = 4096;
    /// What the image booted with, as `image.nix` composes it, over the
    /// toplevel `toplevel()` names.
    const HEAD: &str = "init=/nix/store/xxxx-nixos-system/init console=tty0";

    fn toplevel() -> &'static Path {
        Path::new("/nix/store/xxxx-nixos-system")
    }

    fn medium() -> Medium {
        Medium {
            cluster: "dev".into(),
            host: "dev-3".into(),
            key: Zeroizing::new([7u8; 32]),
            closure: crate::lock::StorePath::try_from(
                "/nix/store/aaaa-nixos-system-dev-3".to_string(),
            )
            .unwrap(),
            relay: Some("default".into()),
            log: iroh_base::SecretKey::from_bytes(&[1u8; 32]).public(),
            holders: vec![iroh_base::SecretKey::from_bytes(&[2u8; 32]).public()],
        }
    }

    /// An image shaped like the build's: the cmdline region at some offset
    /// inside bytes that are nothing else's business, space-padded to its
    /// width and zero-terminated by the section that follows.
    fn image(dir: &Path, regions: &[&str]) -> PathBuf {
        let mut bytes = vec![0xa5u8; OFFSET];
        for text in regions {
            bytes.extend_from_slice(text.as_bytes());
            bytes.extend_from_slice(&[0x00u8; 512]);
        }
        let path = dir.join("012-image.raw");
        std::fs::write(&path, &bytes).unwrap();
        path
    }

    /// The region the build leaves: the image's own words, then padding to
    /// the fixed width.
    fn padded(head: &str, width: usize) -> String {
        format!("{head}{}", " ".repeat(width - head.len()))
    }

    fn b64(medium: &Medium) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(medium.encode().unwrap())
    }

    #[test]
    fn a_store_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let image = image(dir.path(), &[&padded(HEAD, REGION)]);
        let err = write(
            &image,
            toplevel(),
            &medium(),
            Path::new("/nix/store/aaaa-012-image/012-image.raw"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("store path"), "{err}");
    }

    /// A region that is not there is an image that is not one: refuse it, and
    /// leave no unstamped image behind to be written to a disk and booted.
    #[test]
    fn no_marker_is_refused_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        let image = image(dir.path(), &[&padded("console=tty0", REGION)]);

        let err = write(&image, toplevel(), &medium(), &out)
            .unwrap_err()
            .to_string();
        assert!(err.contains("0 times, not once"), "{err}");
        assert!(!out.exists(), "a refused stamp left {}", out.display());
    }

    /// A second hit is corruption, not a choice of regions — the assertion
    /// that has twice caught an image whose UKI was written wrong.
    #[test]
    fn more_than_one_marker_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        let region = padded(HEAD, REGION);
        let image = image(dir.path(), &[&region, &region]);

        let err = write(&image, toplevel(), &medium(), &out)
            .unwrap_err()
            .to_string();
        assert!(err.contains("2 times, not once"), "{err}");
        assert!(!out.exists(), "a refused stamp left {}", out.display());
    }

    /// A birth image is one host's: a region already naming a medium is
    /// spoken for, not a blank to overwrite.
    #[test]
    fn an_already_stamped_image_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        let stamped = padded(&format!("{HEAD} {CMDLINE_KEY}{}", b64(&medium())), REGION);
        let image = image(dir.path(), &[&stamped]);

        let err = write(&image, toplevel(), &medium(), &out)
            .unwrap_err()
            .to_string();
        assert!(err.contains("already stamped"), "{err}");
        assert!(!out.exists(), "a refused stamp left {}", out.display());
    }

    #[test]
    fn a_region_too_small_for_the_medium_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        let image = image(dir.path(), &[&padded(HEAD, HEAD.len() + 16)]);

        let err = write(&image, toplevel(), &medium(), &out)
            .unwrap_err()
            .to_string();
        assert!(err.contains("the region is"), "{err}");
        assert!(!out.exists(), "a refused stamp left {}", out.display());
    }

    #[test]
    fn a_stamp_lands_in_the_region_and_pads_its_tail() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.raw");
        let image = image(dir.path(), &[&padded(HEAD, REGION)]);

        let medium = medium();
        let spent = write(&image, toplevel(), &medium, &out).unwrap();
        let want = format!("{HEAD} {CMDLINE_KEY}{}", b64(&medium));
        assert_eq!(spent.medium, b64(&medium).len());
        assert_eq!(spent.cmdline, want.len());
        assert_eq!(spent.region, REGION);

        let stamped = std::fs::read(&out).unwrap();
        let source = std::fs::read(&image).unwrap();
        assert_eq!(stamped.len(), source.len());
        assert_eq!(stamped[..OFFSET], source[..OFFSET]);
        assert_eq!(stamped[OFFSET + REGION..], source[OFFSET + REGION..]);

        let landed = std::str::from_utf8(&stamped[OFFSET..OFFSET + REGION]).unwrap();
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

        // And a stamped image reads back as one region: the head survives the
        // stamp, so the member finds what palm found.
        let region = region(&out, toplevel()).unwrap();
        assert_eq!(region.at, OFFSET as u64);
        assert_eq!(region.head(), HEAD);
    }

    /// The marker may straddle two reads of the image.
    #[test]
    fn a_marker_across_a_read_boundary_is_still_one_hit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.raw");
        let mut bytes = vec![0xa5u8; CHUNK - HEAD.len() / 2];
        let at = bytes.len();
        bytes.extend_from_slice(padded(HEAD, REGION).as_bytes());
        bytes.extend_from_slice(&[0x00u8; 512]);
        std::fs::write(&path, &bytes).unwrap();

        let region = region(&path, toplevel()).unwrap();
        assert_eq!(region.at, at as u64);
        assert_eq!(region.text.len(), REGION);
    }
}
