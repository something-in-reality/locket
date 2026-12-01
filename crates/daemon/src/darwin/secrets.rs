//! A darwin host's secrets: each secret rekeyed for the host among its managed files, opened with
//! the host's seed and written into its destination in its owner's home, mode 0600, by the
//! process, whose user owns each of them. The user's manifest of written secrets lists the
//! destinations, and a destination it lists that the host's files no longer name is removed.

use std::collections::BTreeSet;
use std::fs::DirBuilder;
use std::io::{self, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Host, Seed};
use protocol::process::{Content, File};
use uzers::os::unix::UserExt as _;

/// The mode of a written secret: read and written by its owner.
const SECRET: u32 = 0o600;

/// The mode of a directory created on the way to a secret: its owner's alone.
const DIRECTORY: u32 = 0o700;

/// Writes each secret among `files`, opened with `seed`, at its path below `user`'s home with mode
/// 0600, creating the directories on the way with mode 0700, and records the destinations in
/// `manifest`. Each is checked to be `user`'s before anything changes; each destination
/// `manifest` lists and `files` no longer names is removed before the rest is written.
///
/// # Errors
///
/// A secret of another user, and a secret or the manifest failing to open, write or remove.
pub(crate) fn write(
    files: &[File],
    seed: &Seed<Host>,
    user: &uzers::User,
    manifest: &Path,
) -> Result<()> {
    let secrets: Vec<_> = files
        .iter()
        .filter_map(|file| match &file.content {
            Content::Secret(secret) => Some((file, secret)),
            Content::Source(_) => None,
        })
        .collect();
    let destination = |file: &File| file.path.below(user.home_dir());
    if let Some((file, _)) = secrets
        .iter()
        .find(|(file, _)| user.name() != file.owner.as_str())
    {
        bail!(
            "secret {} not permitted for user `{}`: owned by `{}`",
            file,
            user.name().to_string_lossy(),
            file.owner
        );
    }
    let destinations: BTreeSet<PathBuf> =
        secrets.iter().map(|(file, _)| destination(file)).collect();
    for written in written(manifest)?.difference(&destinations) {
        match fs_err::remove_file(written) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error).context("failed to remove a stale secret");
            }
            _ => {}
        }
    }
    for (file, secret) in secrets {
        let plaintext = secret
            .open(seed)
            .with_context(|| format!("failed to open the secret of {file}"))?;
        let path = destination(file);
        whole(&path, &plaintext)
            .with_context(|| format!("failed to write `{}`", path.display()))?;
    }
    let listed: String = destinations
        .iter()
        .map(|path| format!("{}\n", path.display()))
        .collect();
    whole(manifest, listed.as_bytes())
        .with_context(|| format!("failed to write the manifest `{}`", manifest.display()))
}

/// Returns the destinations `manifest` lists, one per line; none when it is absent.
fn written(manifest: &Path) -> Result<BTreeSet<PathBuf>> {
    match fs_err::read_to_string(manifest) {
        Ok(text) => Ok(text.lines().map(PathBuf::from).collect()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(error).context("failed to read the manifest of written secrets"),
    }
}

/// Writes `contents` to `path` with mode 0600, whole, in its directory, which is created when
/// absent.
fn whole(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent directory")?;
    DirBuilder::new()
        .recursive(true)
        .mode(DIRECTORY)
        .create(parent)?;
    identity::file::write(path, SECRET, |file| file.write_all(contents))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use identity::Root;

    use super::*;

    // A destination the manifest lists and the host's files no longer name is removed, one the
    // manifest does not list is kept, and the manifest then lists what was written.
    #[test]
    fn secret_the_host_drops_is_removed() {
        let dir = tempfile::tempdir().expect("a directory");
        let dropped = dir.path().join("dropped");
        let own = dir.path().join("own");
        fs_err::write(&dropped, "sealed once").expect("a written secret");
        fs_err::write(&own, "the user's").expect("the user's file");
        let manifest = dir.path().join("state/dev/secrets");
        whole(&manifest, format!("{}\n", dropped.display()).as_bytes()).expect("a manifest");
        write(&[], &laptop(), &dyl(dir.path()), &manifest).expect("the secrets");
        assert!(!dropped.exists());
        assert!(own.exists());
        assert_eq!(written(&manifest).expect("the manifest"), BTreeSet::new());
    }

    /// The user `dyl`, whose home is `home`.
    fn dyl(home: &Path) -> uzers::User {
        uzers::User::new(501, "dyl", 20).with_home_dir(home)
    }

    /// The seed of the darwin host `laptop`.
    fn laptop() -> Seed<Host> {
        Seed::<Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"laptop".parse().expect("a name"))
    }

    /// A secret of `owner` at `path` below its home, holding `plaintext` sealed under `seed`.
    fn secret(seed: &Seed<Host>, owner: &str, path: &str, plaintext: &[u8]) -> File {
        let associated_data = [
            "users/dyl/home/token.secret".to_owned(),
            format!("~/{path}"),
        ];
        File {
            owner: owner.parse().expect("a user name"),
            path: path.to_owned().try_into().expect("a path"),
            content: Content::Secret(protocol::process::RekeyedSecret {
                sealed: seed.seal(&associated_data.each_ref().map(String::as_bytes), plaintext),
                associated_data,
            }),
        }
    }

    // A secret of another user than the process's is refused before anything is written: neither
    // the secret nor the manifest.
    #[test]
    fn secret_of_another_user_is_refused_before_anything_is_written() {
        let dir = tempfile::tempdir().expect("a directory");
        let seed = laptop();
        let manifest = dir.path().join("state/dev/secrets");
        let files = [
            secret(&seed, "dyl", ".config/token", b"dyl's"),
            secret(&seed, "sam", ".config/token", b"sam's"),
        ];
        let refusal = write(&files, &seed, &dyl(dir.path()), &manifest).expect_err("sam's");
        assert!(
            refusal
                .to_string()
                .starts_with("secret ~sam/.config/token not permitted for user `dyl`"),
            "{refusal}"
        );
        assert!(!dir.path().join(".config").exists());
        assert!(!manifest.exists());
    }

    // A written secret is listed in the manifest, and once the host's files drop it, removed.
    #[test]
    fn written_secret_is_removed_once_dropped() {
        let dir = tempfile::tempdir().expect("a directory");
        let seed = laptop();
        let user = dyl(dir.path());
        let manifest = dir.path().join("state/dev/secrets");
        let path = dir.path().join(".config/token");
        write(
            &[secret(&seed, "dyl", ".config/token", b"opened")],
            &seed,
            &user,
            &manifest,
        )
        .expect("the secret");
        assert_eq!(fs_err::read(&path).expect("the secret"), b"opened");
        assert_eq!(
            written(&manifest).expect("the manifest"),
            BTreeSet::from([path.clone()])
        );
        write(&[], &seed, &user, &manifest).expect("no secret");
        assert!(!path.exists());
        assert_eq!(written(&manifest).expect("the manifest"), BTreeSet::new());
    }

    // A secret lands at its destination with mode 0600, the directories on the way 0700, and a
    // second write replaces the first.
    #[test]
    fn secret_is_written_for_its_owner_alone() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join(".config/git/credentials");
        whole(&path, b"first").expect("the secret");
        whole(&path, b"second").expect("the secret again");
        assert_eq!(fs_err::read(&path).expect("the file"), b"second");
        let mode = |path: &Path| {
            fs_err::metadata(path)
                .expect("the file")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&path), SECRET);
        assert_eq!(mode(&dir.path().join(".config/git")), DIRECTORY);
    }
}
