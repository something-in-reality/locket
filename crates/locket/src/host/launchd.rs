//! launchd in place of systemd, on a host with macOS.

use anyhow::Result;

use super::machine::Machine;

/// The job that makes the system of the profile `locket` that of the profile `system`, and activates
/// it.
const SWITCH: &str = "org.nixos.locket-switch";

/// Starts an activation, which continues if it restarts the daemon.
pub(super) async fn switch(machine: &impl Machine) -> Result<()> {
    machine.run("launchctl", &["kickstart", &format!("system/{SWITCH}")]).await.map(drop)
}

/// Returns whether an activation has a process.
pub(super) async fn is_switching(machine: &impl Machine) -> Result<bool> {
    Ok(machine.run("launchctl", &["list", SWITCH]).await?.contains("\"PID\""))
}

// r[macos.failed]
/// Returns the names of the daemons that do not run and whose last exit status is not 0.
pub(super) async fn failed(machine: &impl Machine) -> Result<Vec<String>> {
    let jobs = machine.run("launchctl", &["list"]).await?;
    // The columns are the process or `-`, the status, and the label.
    let ended = jobs.lines().filter_map(|job| job.strip_prefix("-\t")?.split_once("\torg.nixos."));
    Ok(ended.filter(|(status, _)| *status != "0").map(|(_, name)| name.into()).collect())
}

#[cfg(test)]
mod tests {
    use std::{future::ready, io, path::Path};

    use tokio::io::{AsyncRead, AsyncWrite};

    use super::*;

    /// A Mac whose `launchctl` prints this.
    struct Launchctl(&'static str);

    impl Machine for Launchctl {
        fn pipe(
            &self,
            _: &str,
            _: &[&str],
            _: impl AsyncRead,
        ) -> impl Future<Output = Result<String>> {
            ready(Ok(self.0.into()))
        }

        fn read(&self, _: &Path) -> impl Future<Output = io::Result<Option<Vec<u8>>>> {
            ready(Ok(None))
        }

        fn write(&self, _: &Path, _: Option<&[u8]>) -> impl Future<Output = io::Result<()>> {
            ready(Ok(()))
        }

        fn connect(
            &self,
            _: &str,
        ) -> impl Future<Output = io::Result<impl AsyncRead + AsyncWrite + Unpin>> {
            ready(Ok(tokio::io::empty()))
        }
    }

    // r[macos.failed]
    #[tokio::test]
    async fn a_daemon_has_failed_if_it_does_not_run_and_its_status_is_not_0() {
        // The form is that of macOS 27.2.
        let list = "PID\tStatus\tLabel\n-\t3\torg.nixos.exit\n71663\t1\torg.nixos.runs\n\
                    -\t-15\torg.nixos.killed\n-\t0\torg.nixos.ends\n-\t78\tcom.apple.other\n";
        assert_eq!(failed(&Launchctl(list)).await.unwrap(), ["exit", "killed"]);
    }

    #[tokio::test]
    async fn an_activation_runs_while_its_job_has_a_process() {
        assert!(is_switching(&Launchctl("{\n\t\"PID\" = 7;\n};")).await.unwrap());
        assert!(!is_switching(&Launchctl("{\n\t\"LastExitStatus\" = 0;\n};")).await.unwrap());
    }
}
