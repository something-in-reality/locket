//! A RAM disk mounted at a directory, as agenix and sops-nix hold a darwin host's opened secrets:
//! `hdiutil` attaches a `ram://` device, `newfs_hfs` formats it case-sensitive, and `mount`
//! mounts it `nobrowse,nodev,nosuid`. The RAM disk outlives the process that mounted it, and the
//! host's shutdown ends it, as a tmpfs's does.

use std::fs::Permissions;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};
use tracing::{info, warn};

/// The RAM disk's size in 512-byte sectors: 64 MiB, sops-nix's.
const SECTORS: u64 = 131_072;

/// The mode of the RAM disk's root: its owner writes, its group reads, and others pass through.
const MODE: u32 = 0o751;

/// The programs that attach, format and mount the RAM disk, at macOS's own paths.
const HDIUTIL: &str = "/usr/bin/hdiutil";
const NEWFS_HFS: &str = "/sbin/newfs_hfs";
const MOUNT: &str = "/sbin/mount";

/// Mounts a new RAM disk at `directory`, created when it is missing, unless a filesystem is
/// mounted there already, and sets the mode of its root to [`MODE`]. A device that fails to
/// format or mount is detached.
///
/// # Errors
///
/// The directory or its parent failing to read, and a program failing.
pub(crate) fn attach(directory: &Path) -> Result<()> {
    fs_err::create_dir_all(directory)?;
    if !mounted(directory)? {
        #[expect(
            clippy::disallowed_methods,
            reason = "the RAM disk attaches with hdiutil"
        )]
        let mut attach = Command::new(HDIUTIL);
        attach
            .args(["attach", "-nomount"])
            .arg(format!("ram://{SECTORS}"));
        let device = run(&mut attach)?;
        let device = device.trim();
        if device.is_empty() {
            bail!("expected {HDIUTIL} to name the RAM disk's device, found nothing");
        }
        let formatted = format_and_mount(device, directory);
        if let Err(error) = formatted {
            #[expect(
                clippy::disallowed_methods,
                reason = "a RAM disk that fails to mount detaches with hdiutil"
            )]
            let mut detach = Command::new(HDIUTIL);
            detach.args(["detach", "-force", device]);
            if let Err(detached) = run(&mut detach) {
                warn!(
                    device,
                    error = format!("{detached:#}"),
                    "detaching the RAM disk"
                );
            }
            return Err(error);
        }
        info!(device, directory = %directory.display(), "mounted a RAM disk");
    }
    fs_err::set_permissions(directory, Permissions::from_mode(MODE))?;
    Ok(())
}

/// Formats `device` as a case-sensitive HFS+ volume and mounts it at `directory`.
fn format_and_mount(device: &str, directory: &Path) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the RAM disk is formatted with newfs_hfs"
    )]
    let mut format = Command::new(NEWFS_HFS);
    format.args(["-s", "-v", "belmont", device]);
    run(&mut format)?;
    #[expect(clippy::disallowed_methods, reason = "the RAM disk mounts with mount")]
    let mut mount = Command::new(MOUNT);
    mount
        .args(["-t", "hfs", "-o", "nobrowse,nodev,nosuid", device])
        .arg(directory);
    run(&mut mount)?;
    Ok(())
}

/// Returns whether a filesystem is mounted at `directory`: its device differs from its
/// parent's, as `mountpoint(1)` decides.
fn mounted(directory: &Path) -> Result<bool> {
    let parent = directory
        .parent()
        .with_context(|| format!("expected {} to have a parent", directory.display()))?;
    Ok(fs_err::metadata(directory)?.dev() != fs_err::metadata(parent)?.dev())
}

/// Runs `command` to its exit and returns what it wrote to its output.
fn run(command: &mut Command) -> Result<String> {
    let program = format!("{command:?}");
    let output = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {program}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("{program} exited with {}: {}", output.status, error.trim());
    }
    String::from_utf8(output.stdout).with_context(|| format!("reading the output of {program}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A RAM disk the test mounted, detached when the test ends.
    struct Mounted<'a>(&'a Path);

    impl Drop for Mounted<'_> {
        fn drop(&mut self) {
            #[expect(
                clippy::disallowed_methods,
                reason = "the test detaches the RAM disk it mounted"
            )]
            let mut detach = Command::new(HDIUTIL);
            detach.args(["detach", "-force"]).arg(self.0);
            if let Err(error) = run(&mut detach) {
                eprintln!("detaching the test's RAM disk: {error:#}");
            }
        }
    }

    // A RAM disk mounts once at its directory, and attaching again keeps it: the files written
    // to it stay, and its root takes the mode.
    #[test]
    #[ignore = "attaches and mounts a RAM disk, which a nix build's sandbox refuses; run with \
                `nix develop -c cargo nextest run -p belmont-host --run-ignored only ramdisk`"]
    fn ram_disk_mounts_once_at_its_directory() {
        let dir = tempfile::tempdir().expect("a directory");
        let secrets = dir.path().join("secrets.d");
        attach(&secrets).expect("a RAM disk");
        let _mounted = Mounted(&secrets);
        assert!(mounted(&secrets).expect("the directory"));
        fs_err::write(secrets.join("held"), "in memory").expect("a file");

        attach(&secrets).expect("the RAM disk again");
        assert_eq!(
            fs_err::read_to_string(secrets.join("held")).expect("the file"),
            "in memory"
        );
        let mode = fs_err::metadata(&secrets).expect("the root").mode() & 0o7777;
        assert_eq!(mode, MODE);
    }
}
