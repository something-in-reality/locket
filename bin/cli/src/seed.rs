//! `belmont seed new`: the root seed, created at the seed's path.

use anyhow::{Context as _, Result};
use identity::{Root, Seed};

use crate::settings::Settings;

/// Creates the root seed at the seed's path, refusing a file already there.
pub(crate) fn run(settings: &Settings) -> Result<()> {
    let path = settings.seed()?;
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
    })?;
    println!("created the root seed at {}", path.display());
    Ok(())
}
