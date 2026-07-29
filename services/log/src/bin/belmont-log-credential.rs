//! belmont-log-credential — the broker's root credential, rendered. The log
//! host derives it from the credential systemd hands it and writes the
//! environment file the broker starts under, in tmpfs, root-only.
//!
//! It is a unit of its own rather than the broker's `ExecStartPre` because
//! systemd reads `EnvironmentFile=` before a unit's first `Exec` runs: a file
//! the broker itself renders could never be a file the broker reads.
//!
//! The same derivation reaches the other two sides without this file: the
//! seed-holder re-derives it from the seed to dial as root, and members
//! present accounts of their own. Nothing is copied anywhere.

use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use belmont_log::{ROOT_USER, credential};
use protocol::Credential;
use zeroize::Zeroizing;

const USAGE: &str = "usage: belmont-log-credential <env-file>";

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = match (args.next(), args.next()) {
        (Some(path), None) => PathBuf::from(path),
        _ => bail!(USAGE),
    };
    let identity = Credential::from_boot()?;
    render(&path, &credential::root(&identity.host_root))?;
    println!(
        "belmont-log-credential: the broker's root is {} at {}",
        ROOT_USER,
        path.display()
    );
    Ok(())
}

/// Write the environment iggy reads its root account from. The file is
/// created empty at its final mode, so the credential never sits under a
/// wider one, and systemd's manager — not the broker's dynamic user — is
/// what reads it back.
fn render(path: &Path, secret: &Zeroizing<String>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        std::fs::set_permissions(parent, Permissions::from_mode(0o700))
            .with_context(|| format!("setting the mode of {}", parent.display()))?;
    }
    // The previous boot's file is 0400 and reopening it for writing would
    // need the mode it deliberately lacks; a render replaces it outright.
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("replacing {}", path.display())),
    }
    let mut file =
        std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
    file.set_permissions(Permissions::from_mode(0o400))
        .with_context(|| format!("setting the mode of {}", path.display()))?;
    let body = Zeroizing::new(format!(
        "IGGY_ROOT_USERNAME={ROOT_USER}\nIGGY_ROOT_PASSWORD={}\n",
        secret.as_str()
    ));
    file.write_all(body.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the broker starts under: the two variables iggy refuses one of
    /// without the other, and a mode nobody but the manager reads.
    #[test]
    fn the_environment_names_both_halves_of_the_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("belmont-log/env");
        render(&path, &Zeroizing::new("abc123".into())).unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            written,
            "IGGY_ROOT_USERNAME=iggy\nIGGY_ROOT_PASSWORD=abc123\n"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o400
        );
    }

    /// Rendering is idempotent: activation runs it on every boot and the
    /// second run overwrites the first rather than refusing.
    #[test]
    fn a_second_render_replaces_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("belmont-log/env");
        render(&path, &Zeroizing::new("one".into())).unwrap();
        render(&path, &Zeroizing::new("two".into())).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("two"));
    }
}
