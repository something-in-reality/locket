//! `locket key new` and `locket key words`: the key, the root seed, in the file at `$LOCKET_KEY`
//! or `~/.config/locket/key`. `locket key credential` writes a host's credential, which the key
//! derives, for a machine that exists: one no provider makes and stamps.

use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Credential, Names, Root, Seed};
use locket::Name;

use crate::files::Files;
use crate::render;

/// The variable that names the key's file.
const VARIABLE: &str = "LOCKET_KEY";

/// Returns the path of the key's file: `$LOCKET_KEY`, or `~/.config/locket/key`.
///
/// # Errors
///
/// Returns an error where neither `$LOCKET_KEY` nor the home directory is known.
pub fn path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(VARIABLE) {
        return Ok(path.into());
    }
    let home = std::env::home_dir().context("no home directory, and no `$LOCKET_KEY`")?;
    Ok(home.join(".config/locket/key"))
}

/// Reads the key.
///
/// # Errors
///
/// Returns an error where the file does not read or holds no key.
pub fn read() -> Result<Seed<Root>> {
    let path = path()?;
    Seed::<Root>::read(&path)
        .with_context(|| format!("failed to read the key `{}`", path.display()))
}

/// Makes a new key in a new file, and prints its path and id.
///
/// # Errors
///
/// Returns an error where a file is at the path already, or the file does not write.
pub fn new() -> Result<()> {
    let path = path()?;
    let root = Seed::<Root>::create_new(&path)
        .with_context(|| format!("failed to make the key `{}`", path.display()))?;
    println!("made the key {}", path.display());
    println!("id {}", root.id());
    Ok(())
}

/// Writes the credential of the host `host` of the locket `files`, which `root` derives, to a new
/// file at `path`, readable by its owner alone: on the locket's relay, as a provider stamps it in
/// a machine it makes. A person installs it where the host's module reads it.
///
/// # Errors
///
/// Returns an error where `locket.toml` states no host `host`, and an I/O error, of kind
/// [`AlreadyExists`](io::ErrorKind::AlreadyExists) where a file is at `path`.
pub fn credential(root: &Seed<Root>, files: &Files, host: &Name, path: &Path) -> Result<()> {
    if !files.manifest.hosts.contains_key(host) {
        bail!("`{host}` is no host of `{}`", manifest::Manifest::FILE);
    }
    let names = Names {
        locket: files.manifest.name.clone(),
        host: host.clone(),
    };
    let credential = Credential::new(root, names, files.manifest.relay.clone());
    identity::file::create_new(path, 0o600, |file| file.write_all(&credential.to_bytes()))
        .with_context(|| format!("failed to write the credential `{}`", path.display()))
}

/// Prints the key's words to standard output, which is a terminal.
///
/// # Errors
///
/// Returns an error where standard output is no terminal, or the key does not read.
pub fn words() -> Result<()> {
    let mut out = io::stdout().lock();
    if !out.is_terminal() {
        bail!("the key's words print to a terminal alone");
    }
    let root = read()?;
    out.write_all(render::words(&root.words()).as_bytes())?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use identity::Host;

    use super::*;

    // A host's credential is the one the key derives on the locket's relay, written once: a file
    // at the path, or a host `locket.toml` does not state, is refused.
    #[test]
    fn a_host_s_credential_is_written_once_and_only_for_a_host_of_the_locket() {
        let directory = tempfile::tempdir().expect("a directory");
        let text = "name = \"home\"\nstores = [\"exeter\"]\nrelay = \"https://relay.example.org\"\n\
                    [hosts.exeter]\nplatform = \"x86_64-linux\"\n\
                    [hosts.laptop]\nplatform = \"aarch64-darwin\"\n";
        std::fs::write(directory.path().join(manifest::Manifest::FILE), text).expect("locket.toml");
        let files = Files::read(directory.path()).expect("the locket");
        let root = Seed::<Root>::generate();
        let path = directory.path().join("laptop/locket");
        let laptop = Name::from_static("laptop");
        credential(&root, &files, &laptop, &path).expect("the credential is written");
        let written = Credential::<Host>::read(&path).expect("a credential");
        let names = Names {
            locket: Name::from_static("home"),
            host: laptop.clone(),
        };
        let derived = Credential::new(&root, names, files.manifest.relay.clone());
        assert_eq!(written.to_bytes(), derived.to_bytes());
        let again = credential(&root, &files, &laptop, &path).expect_err("a file is there");
        let kind = again.downcast_ref::<io::Error>().map(io::Error::kind);
        assert_eq!(kind, Some(io::ErrorKind::AlreadyExists), "{again:#}");
        let other = directory.path().join("york");
        let york = Name::from_static("york");
        assert!(credential(&root, &files, &york, &other).is_err());
        assert!(!other.exists());
    }
}
