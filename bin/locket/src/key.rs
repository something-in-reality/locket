//! `locket key new` and `locket key words`: the key, the root seed, in the file at `$LOCKET_KEY`
//! or `~/.config/locket/key`.

use std::io::{self, IsTerminal as _, Write as _};
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use identity::{Root, Seed};

use crate::render;

/// The variable that names the key's file.
const VARIABLE: &str = "LOCKET_KEY";

/// Returns the path of the key's file: `$LOCKET_KEY`, or `~/.config/locket/key`.
///
/// # Errors
///
/// Returns an error where neither `$LOCKET_KEY` nor the home directory is known.
pub(crate) fn path() -> Result<PathBuf> {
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
pub(crate) fn read() -> Result<Seed<Root>> {
    let path = path()?;
    Seed::<Root>::read(&path).with_context(|| format!("failed to read the key `{}`", path.display()))
}

/// Makes a new key in a new file, and prints its path and id.
///
/// # Errors
///
/// Returns an error where a file is at the path already, or the file does not write.
pub(crate) fn new() -> Result<()> {
    let path = path()?;
    let root = Seed::<Root>::create_new(&path)
        .with_context(|| format!("failed to make the key `{}`", path.display()))?;
    println!("made the key {}", path.display());
    println!("id {}", root.id());
    Ok(())
}

/// Prints the key's words to standard output, which is a terminal.
///
/// # Errors
///
/// Returns an error where standard output is no terminal, or the key does not read.
pub(crate) fn words() -> Result<()> {
    let mut out = io::stdout().lock();
    if !out.is_terminal() {
        bail!("the key's words print to a terminal alone");
    }
    let root = read()?;
    out.write_all(render::words(&root.words()).as_bytes())?;
    out.flush()?;
    Ok(())
}
