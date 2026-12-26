//! The system of the host.

use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use anyhow::{Context, Result};
use locket_core::{Archive, Encrypted, Failed, HostName, Log, Outcome, SecretKey, System};
use tokio::io::empty;
use tokio::process::Command;
use tokio::time::sleep;

use super::state::publish;
use crate::process::output;

/// The directory with the encrypted secrets of each system, in a file with the name of its path.
const SECRETS: &str = "/var/lib/locket/secrets";

/// Writes the secrets of the running system into the directory `/run/secrets`.
pub(crate) fn decrypt_secrets(key: &SecretKey) -> Result<()> {
    let system = fs::canonicalize("/run/current-system")?;
    let file = fs::read(Path::new(SECRETS).join(system.file_name().unwrap_or_default()))?;
    for (name, secret) in serde_json::from_slice::<BTreeMap<String, Encrypted>>(&file)? {
        let path = Path::new("/run/secrets").join(name);
        fs::create_dir_all(path.parent().unwrap_or(&path))?;
        fs::write(path, &*secret.decrypt(key)?)?;
    }
    Ok(())
}

/// Copies the store paths and the secrets of `system` to this host.
pub(crate) async fn copy(system: &System, log: &impl Log) -> Result<()> {
    fs::create_dir_all(SECRETS)?;
    let secrets = Path::new(SECRETS).join(system.path.file_name().unwrap_or_default());
    fs::write(secrets, serde_json::to_vec(&system.secrets)?)?;
    if output(nix_store("--check-validity").arg(&system.path), empty()).await.is_err() {
        output(nix_store("--realise").args(&system.cached), empty()).await?;
        for Archive { path, contents } in &system.archives {
            let missing = || format!("the log has no archive of `{}`", path.display());
            let contents = log.load(*contents).await.with_context(missing)?;
            output(&mut nix_store("--import"), contents).await?;
        }
    }
    Ok(())
}

fn nix_store(operation: &str) -> Command {
    let mut command = Command::new("nix-store");
    command.arg(operation);
    command
}

/// Switches to `system`. This restarts the daemon if its unit has changed.
pub(crate) async fn switch(system: &System, key: &SecretKey) -> Outcome {
    let status = Command::new("locket-switch").arg(&system.path).status().await;
    match status.map(|status| status.code()) {
        Ok(Some(0)) => {
            let renewed = renew_secrets(&system.secrets, key).await;
            let failed = |error| Outcome::Failed(format!("the secrets are missing: {error:#}"));
            renewed.map_or_else(failed, |()| Outcome::Switched)
        }
        // r[host.once]
        Ok(Some(3)) => Outcome::CameBack("the system did not start".into()),
        Ok(Some(4)) => Outcome::Pending,
        Ok(_) => Outcome::Failed(journal("--identifier=locket-switch").await),
        Err(error) => Outcome::Failed(error.to_string()),
    }
}

/// Decrypts the secrets again if `/run/secrets` does not have them, and starts the units that have
/// failed without them.
///
/// This is so if the system has been started before this host received its secrets.
async fn renew_secrets(secrets: &BTreeMap<String, Encrypted>, key: &SecretKey) -> Result<()> {
    let has = |(name, secret): (&String, &Encrypted)| {
        let file = fs::read(Path::new("/run/secrets").join(name));
        file.is_ok_and(|file| secret.decrypt(key).is_ok_and(|secret| *secret == file))
    };
    if secrets.iter().all(has) {
        return Ok(());
    }
    systemctl(&["restart", "locket-secrets"]).await?;
    for unit in failed_units().await? {
        if systemctl(&["cat", &unit]).await?.contains("/run/secrets/") {
            systemctl(&["restart", &unit]).await?;
        }
    }
    Ok(())
}

async fn systemctl(arguments: &[&str]) -> Result<String> {
    output(Command::new("systemctl").args(arguments), empty()).await
}

// r[host.units]
/// Publishes the units that have failed.
pub(crate) async fn publish_failed(host: &HostName, log: &impl Log) {
    let mut published = None;
    loop {
        sleep(Duration::from_secs(10)).await;
        let Ok(units) = failed_units().await.map(Some) else { continue };
        if units != published {
            let mut failures = BTreeMap::new();
            for unit in units.iter().flatten() {
                let reason = journal(&format!("--unit={unit}")).await;
                failures.insert(format!("{host}/{unit}"), Failed { reason, event: None });
            }
            publish(log, &host.to_string(), failures).await;
            published = units;
        }
    }
}

async fn failed_units() -> Result<Vec<String>> {
    let list = ["list-units", "--state=failed", "--plain", "--no-legend", "--full"];
    Ok(units(&systemctl(&list).await?))
}

/// Returns the names of the units in a list of `systemctl`.
fn units(list: &str) -> Vec<String> {
    list.lines().filter_map(|line| line.split_whitespace().next()).map(Into::into).collect()
}

/// Returns the last lines of the journal that match `filter`.
async fn journal(filter: &str) -> String {
    let mut journal = Command::new("journalctl");
    let lines = output(journal.args([filter, "--lines=20", "--output=cat"]), empty());
    lines.await.unwrap_or_else(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // r[host.units]
    #[test]
    fn a_failed_unit_is_the_first_word_of_its_line() {
        let list =
            "mail.service loaded failed failed Mail\nbackup@a.service loaded failed failed B\n";
        assert_eq!(units(list), ["mail.service", "backup@a.service"]);
    }
}
