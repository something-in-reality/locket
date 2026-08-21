//! The UKI: kernel, initrd and cmdline in the one PE binary the firmware
//! runs. It is the generic system's own boot image. [`Closure::attribute`]
//! realises it from the same evaluation the generic toplevel comes from, so
//! its cmdline names that toplevel and a host's toplevel cannot reach a UKI
//! at all. Per nix system double there is one, byte for byte, and the disks
//! of every host of that double carry it unchanged.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use lock::Hash;

use crate::{Closure, Options};

/// The attribute the UKI is realised from.
const UKI: &str = "uki";

/// A realised UKI, and the address of its bytes: the generic half of an
/// image's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uki {
    path: PathBuf,
    digest: Hash,
}

impl Uki {
    /// Builds the UKI for `closure`'s system double, under the `options` the
    /// closure itself was realised with.
    ///
    /// It is the same evaluation, so the cmdline names that closure's toplevel.
    pub async fn build(closure: &Closure, options: &Options) -> Result<Self> {
        Self::read(efi(closure.attribute(UKI, options).await?.path())?)
    }

    /// Reads the UKI at `path`, addressed by its bytes.
    pub(crate) fn read(path: PathBuf) -> Result<Self> {
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        Ok(Uki {
            digest: Hash::of(&bytes),
            path,
        })
    }

    /// Returns the UKI file itself.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the address of the UKI's bytes.
    ///
    /// Every host of one system double shares it, which is the generic image
    /// made visible in its name.
    pub fn digest(&self) -> Hash {
        self.digest
    }
}

/// Returns the UKI inside the realised attribute: `system.build.uki` is a
/// directory holding exactly one `.efi`, named by nixpkgs.
fn efi(dir: &Path) -> Result<PathBuf> {
    let found: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading the uki {}", dir.display()))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "efi"))
        .collect();
    let [uki] = found.as_slice() else {
        bail!(
            "expected one `.efi` in {}, found {}",
            dir.display(),
            found.len()
        )
    };
    Ok(uki.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The UKI is found by what it is, so a nixpkgs rename of the file is a
    // named refusal here rather than a malformed ESP.
    #[test]
    fn uki_is_the_one_efi_in_the_attribute() {
        let dir = tempfile::tempdir().unwrap();
        let err = efi(dir.path()).unwrap_err().to_string();
        assert!(err.contains("expected one `.efi`"), "{err}");

        std::fs::write(dir.path().join("nixos.efi"), b"pe").unwrap();
        assert_eq!(efi(dir.path()).unwrap(), dir.path().join("nixos.efi"));

        std::fs::write(dir.path().join("other.efi"), b"pe").unwrap();
        assert!(efi(dir.path()).is_err());
    }
}
