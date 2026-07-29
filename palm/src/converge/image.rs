//! `palm image`: the disk a machine boots. One generic image per architecture
//! — what a provider uploads.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};

use crate::Seed;
use crate::converge::nix;
use crate::lock::manifest::{Architecture, System};
use crate::repo::remote;

/// What an image was asked for. A bare architecture is the generic artifact;
/// `<cluster-dir>/<host>` names a host, and the architecture comes from the
/// manifest rather than being typed a second time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Arch(Architecture),
    Host { cluster: PathBuf, host: String },
}

impl FromStr for Target {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        if let Some(arch) = Architecture::ALL.into_iter().find(|a| a.as_str() == s) {
            return Ok(Target::Arch(arch));
        }
        let path = Path::new(s);
        let cluster = path.parent().filter(|c| !c.as_os_str().is_empty());
        let host = path
            .file_name()
            .and_then(|h| h.to_str())
            .filter(|h| !h.is_empty());
        match (cluster, host) {
            (Some(cluster), Some(host)) => Ok(Target::Host {
                cluster: cluster.to_path_buf(),
                host: host.to_string(),
            }),
            _ => {
                bail!("`{s}` is neither an architecture (x86_64|aarch64) nor <cluster-dir>/<host>")
            }
        }
    }
}

/// Build the image `target` names and write it to `out`. The generic form
/// holds no identity, so it needs no seed; `seed` is the host form's, and the
/// host form waits on a carrier for the identity it would hold.
pub fn run(_seed: &Seed, target: &Target, closure: bool, out: Option<&Path>) -> Result<()> {
    match target {
        Target::Arch(arch) => {
            if closure {
                bail!("--with-closure ships one host's closure; a generic image names no host");
            }
            let root = remote::fetch_tree_here()?;
            let system = System::linux(*arch);
            let image = nix::build_image(
                &root,
                system.as_str(),
                None,
                crate::lock::manifest::default_jobs(),
                crate::lock::manifest::default_cores(),
            )?;
            let out = out.map_or_else(
                || PathBuf::from(format!("{}.img", arch.as_str())),
                Path::to_path_buf,
            );
            copy(&image, &out)?;
            println!("{}: {}", system.as_str(), out.display());
            Ok(())
        }
        Target::Host { host, .. } => bail!(
            "image for host `{host}`: not implemented — a host's identity was \
             stamped into its image's kernel cmdline, and the carrier that \
             replaces it does not exist yet"
        ),
    }
}

/// Lift the raw image out of the store, writable — the store's copy is
/// read-only and every host's; what leaves here is an artifact to upload.
fn copy(raw: &Path, out: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::copy(raw, out)
        .with_context(|| format!("copying {} to {}", raw.display(), out.display()))?;
    std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o644))
        .with_context(|| format!("restricting {}", out.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_argument_says_which_image_this_is() {
        assert_eq!(
            "x86_64".parse::<Target>().unwrap(),
            Target::Arch(Architecture::X86_64)
        );
        assert_eq!(
            "aarch64".parse::<Target>().unwrap(),
            Target::Arch(Architecture::Aarch64)
        );
        assert_eq!(
            "clusters/dev/dev-3".parse::<Target>().unwrap(),
            Target::Host {
                cluster: PathBuf::from("clusters/dev"),
                host: "dev-3".into()
            }
        );
        // A nix double is not an architecture, and a bare name is not a host.
        for bad in ["x86_64-linux", "dev-3", ""] {
            assert!(bad.parse::<Target>().is_err(), "{bad} should be refused");
        }
    }

    /// A host's image carried its identity in the bytes; naming a host says so
    /// rather than writing a disk that boots into nobody.
    #[test]
    fn a_host_image_is_refused_by_name() {
        let target = "clusters/dev/dev-3".parse::<Target>().unwrap();
        let err = run(&Seed::test_only([7u8; 32]), &target, false, None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("dev-3") && err.contains("not implemented"),
            "{err}"
        );
    }
}
