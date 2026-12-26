//! The system of the host.

use std::process::Stdio;
use std::{collections::BTreeMap, ffi::OsStr, fs, io, path::Path, pin::pin, time::Duration};

use locket_core::{Encrypted, Failed, HostName, Log, Outcome, SecretKey, System};
use tokio::io::{AsyncRead, empty};
use tokio::process::Command;
use tokio::time::sleep;

use crate::state::publish;

/// A link to the system that runs.
pub(crate) const RUNNING: &str = "/run/current-system";

/// The directory with the encrypted secrets of each system, in a file with the name of its path.
const SECRETS: &str = "/var/lib/locket/secrets";

/// Writes the secrets of the running system into the directory `/run/secrets`.
pub(crate) fn decrypt_secrets(key: &SecretKey) -> crate::Result<()> {
    let system = fs::canonicalize(RUNNING)?;
    let file = fs::read(Path::new(SECRETS).join(system.file_name().unwrap_or_default()))?;
    for (name, secret) in serde_json::from_slice::<BTreeMap<String, Encrypted>>(&file)? {
        let path = Path::new("/run/secrets").join(name);
        fs::create_dir_all(path.parent().unwrap_or(&path))?;
        fs::write(path, &*secret.decrypt(key)?)?;
    }
    Ok(())
}

/// Copies `system` to this host, and tries again until it succeeds.
pub(crate) async fn copy(system: &System, log: &impl Log) {
    let mut interval = Duration::from_secs(1);
    while let Err(error) = try_copy(system, log).await {
        tracing::warn!("{} can't be copied: {error}", system.path.display());
        sleep(interval).await;
        interval = (2 * interval).min(Duration::from_secs(100));
    }
}

async fn try_copy(system: &System, log: &impl Log) -> io::Result<()> {
    fs::create_dir_all(SECRETS)?;
    let secrets = Path::new(SECRETS).join(system.path.file_name().unwrap_or_default());
    fs::write(secrets, serde_json::to_vec(&system.secrets)?)?;
    let check = [OsStr::new("--check-validity"), system.path.as_ref()];
    if run("nix-store", check, empty()).await.is_err() {
        let cached = system.cached.iter().map(AsRef::as_ref);
        run("nix-store", [OsStr::new("--realise")].into_iter().chain(cached), empty()).await?;
        for archive in &system.archives {
            let contents = log.load(archive.contents).await.ok_or(io::ErrorKind::NotFound)?;
            run("nix-store", ["--import"], contents).await?;
        }
    }
    Ok(())
}

/// Switches to the system `path`. If this succeeds in place, `locketd` is restarted before it
/// returns.
pub(crate) async fn switch(path: &Path) -> Outcome {
    match Command::new("locket-switch").arg(path).status().await.map(|status| status.code()) {
        Ok(Some(0)) => Outcome::Switched,
        // r[host.once]
        Ok(Some(3)) => Outcome::CameBack("the system did not start".into()),
        Ok(Some(4)) => Outcome::Pending,
        Ok(_) => Outcome::Failed(journal("--identifier=locket-switch").await),
        Err(error) => Outcome::Failed(error.to_string()),
    }
}

// r[host.units]
/// Publishes the units that have failed.
pub(crate) async fn publish_failed(host: &HostName, log: &impl Log) {
    let mut published = None;
    loop {
        sleep(Duration::from_secs(10)).await;
        let list = ["list-units", "--state=failed", "--plain", "--no-legend", "--full"];
        let Ok(list) = run("systemctl", list, empty()).await else { continue };
        let units = Some(units(&list));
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

/// Returns the names of the units in a list of `systemctl`.
fn units(list: &str) -> Vec<String> {
    list.lines().filter_map(|line| line.split_whitespace().next()).map(Into::into).collect()
}

/// Returns the last lines of the journal that match `filter`.
async fn journal(filter: &str) -> String {
    let lines = run("journalctl", [filter, "--lines=20", "--output=cat"], empty()).await;
    lines.unwrap_or_else(|error| error.to_string())
}

/// Runs a program, and returns its output. If it fails, the error is what it has printed.
async fn run(
    program: &str,
    arguments: impl IntoIterator<Item: AsRef<OsStr>>,
    input: impl AsyncRead,
) -> io::Result<String> {
    let mut command = Command::new(program);
    command.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.kill_on_drop(true).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        // A program that fails does not read its input to the end.
        let _ = tokio::io::copy(&mut pin!(input), &mut stdin).await;
    }
    let output = child.wait_with_output().await?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    let printed = output.status.success().then(|| text(&output.stdout));
    printed.ok_or_else(|| io::Error::other(text(&output.stderr)))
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

    #[tokio::test]
    async fn a_program_returns_its_output_or_its_error() {
        assert_eq!(run("cat", ["-"], &b"input\n"[..]).await.unwrap(), "input");
        // It ends before it has read its input.
        let input = tokio::io::repeat(0);
        let error = run("sh", ["-c", "echo no >&2; exit 1"], input).await.unwrap_err();
        assert_eq!(error.to_string(), "no");
    }
}
