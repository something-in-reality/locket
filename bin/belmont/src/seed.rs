//! `belmont seed new`: the root seed, created at the seed's path.

use std::path::Path;

use anyhow::{Context as _, Result};
use identity::{Root, Seed};

use crate::settings::Settings;

/// Creates the root seed at the seed's path, refusing a file already there.
pub(crate) fn run(settings: &Settings) -> Result<()> {
    let path = settings.seed()?;
    create(&path)?;
    eprintln!(
        "created the root seed at {}; back it up: every key derives from it",
        path.display()
    );
    Ok(())
}

/// Creates a root seed at `path`, and the directories above it, refusing a file already there.
pub(crate) fn create(path: &Path) -> Result<Seed<Root>> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs_err::create_dir_all(parent)?;
    }
    Seed::<Root>::create_new(path).with_context(|| {
        format!(
            "creating the root seed at {}; a seed already there is kept",
            path.display()
        )
    })
}
