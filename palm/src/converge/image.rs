//! `palm image`: the disk a machine boots. One generic image per architecture
//! — what a provider uploads — and one host's, which is that same image with
//! the host's medium stamped into its kernel cmdline.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};

use crate::Seed;
use crate::converge::{build, nix, stamp};
use crate::lock::manifest::{Architecture, System};
use crate::mesh::enroll::Medium;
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

/// Build the image `target` names and write it to `out`. The generic
/// form holds no identity; the host form is stamped, and `closure` ships that
/// host's toplevel in the image's pool so its first convergence reads no
/// bytes off the mesh.
pub fn run(seed: &Seed, target: &Target, closure: bool, out: Option<&Path>) -> Result<()> {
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
            copy(&image.raw, &out)?;
            println!("{}: {}", system.as_str(), out.display());
            Ok(())
        }
        Target::Host { cluster, host } => {
            let (src, resolved) = build::source(seed, cluster)?;
            let decl = resolved.lock.hosts.get(host.as_str()).with_context(|| {
                format!(
                    "cluster `{}` declares no host `{host}`",
                    resolved.lock.cluster
                )
            })?;
            // The medium names the closure whether or not it rides along:
            // enrolment realises it from the host's own pool or through its
            // own face, and that is the same call.
            let toplevel = nix::build(
                &src.root,
                &resolved.path,
                host,
                "toplevel",
                resolved.lock.jobs(),
                resolved.lock.cores(),
            )?;
            let image = nix::build_image(
                &src.root,
                decl.system.as_str(),
                closure.then_some(toplevel.as_path()),
                resolved.lock.jobs(),
                resolved.lock.cores(),
            )?;
            let out = out.map_or_else(
                || PathBuf::from(default_name(&resolved.lock.cluster, host, closure)),
                Path::to_path_buf,
            );
            let medium = Medium::of(seed, &resolved.lock, host, &toplevel)?;
            let spent = stamp::write(&image.raw, &image.toplevel, &medium, &out)?;
            println!(
                "{host}: {} — medium {} bytes, cmdline {}/{} bytes",
                out.display(),
                spent.medium,
                spent.cmdline,
                spent.region
            );
            Ok(())
        }
    }
}

/// `<cluster>-<host>.img`, and `-bootstrap` when the closure rides along.
fn default_name(cluster: &str, host: &str, closure: bool) -> String {
    let suffix = if closure { "-bootstrap" } else { "" };
    format!("{cluster}-{host}{suffix}.img")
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

    #[test]
    fn the_default_name_derives_from_the_argument() {
        assert_eq!(default_name("dev", "dev-3", false), "dev-dev-3.img");
        assert_eq!(
            default_name("dev", "local-server", true),
            "dev-local-server-bootstrap.img"
        );
    }
}
