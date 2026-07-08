//! The operator's log standing: provision the reader, cache its credential.
//! Bridges the seed-holding ceremony (which mints the standing) and the
//! seedless `palm status` (which reads it).

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use event_log::Log;

use crate::Seed;
use crate::seed::identity;

/// Open the log as the broker root, the door a seed-holding ceremony uses: the
/// root password is a derived leaf, so publish and provision never depend on a
/// delivered file or the stock fallback.
pub(crate) async fn root_log(seed: &Seed, cluster: &str) -> Result<Log> {
    let token = identity::log_token(seed, cluster)?;
    Log::open_as(event_log::LOCAL, event_log::ROOT_USER, token.trim()).await
}

/// Provision the operator's read-only reader and refresh the local standing
/// file — the ceremony's one act that lets a later seedless `palm status`
/// authenticate. The broker must be listening; a cluster with no log has no
/// reader to stand.
pub(crate) fn stand(seed: &Seed, cluster: &str) -> Result<()> {
    let token = identity::operator_log_token(seed, cluster)?;
    tokio::runtime::Runtime::new()?.block_on(async {
        root_log(seed, cluster)
            .await?
            .ensure_reader(identity::OPERATOR_LOG_USER, token.trim())
            .await
    })?;
    write_standing(cluster, token.trim())
}

/// The operator's local log standing:
/// `$XDG_CONFIG_HOME/012/<cluster>/log.token` (`~/.config/…` by default). A
/// derived cache, not a secret store: the deploy ceremony re-derives it from
/// the seed and overwrites it, so it rotates with the seed and holds only what
/// the next ceremony would rewrite — the same category as the operator's ssh
/// key, local standing that never enters the lock or the store.
fn token_path(cluster: &str) -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .context("no XDG_CONFIG_HOME or HOME to place the operator standing")?;
    Ok(base.join("012").join(cluster).join("log.token"))
}

fn write_standing(cluster: &str, token: &str) -> Result<()> {
    let path = token_path(cluster)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("writing {}", path.display()))?;
    // Tighten the mode even if the file pre-existed with looser bits.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    writeln!(file, "{token}").with_context(|| format!("writing {}", path.display()))
}

/// Read the operator's local standing, the seedless credential `palm status`
/// presents. Absence is a clear directive, never a silent fall to stock.
pub fn standing(cluster: &str) -> Result<String> {
    let path = token_path(cluster)?;
    std::fs::read_to_string(&path)
        .map(|s| s.trim().to_string())
        .map_err(|_| {
            anyhow!(
                "no operator standing at {} — run a ceremony first (palm deploy)",
                path.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    // nextest runs each test in its own process, so pinning XDG_CONFIG_HOME here
    // does not race a sibling test.
    #[test]
    fn standing_roundtrips_at_0600() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: single-threaded test process (nextest isolation).
        unsafe { std::env::set_var("XDG_CONFIG_HOME", dir.path()) };

        assert!(
            standing("dev").is_err(),
            "absent standing is an error, never a stock fallback"
        );
        write_standing("dev", "deadbeef").unwrap();
        assert_eq!(standing("dev").unwrap(), "deadbeef");

        let mode = std::fs::metadata(token_path("dev").unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
