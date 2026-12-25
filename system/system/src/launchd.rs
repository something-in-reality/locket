//! What launchd says of a Mac: how the jobs of its backup ended (`nix/modules/backup/darwin.nix`), as the events of
//! `locket.failure.v2` and `locket.backup.v2`: launchd counts the runs of each since the Mac started, and
//! knows how the last one exited, and the job writes the output of that one to its file in
//! [`LOGS`].

use std::convert::Infallible;
use std::time::Duration;

use host::Result;
use locket::schema::backup::JOB;
use locket::schema::nix::tail;
use locket::schema::service::{Failure, SUCCESS};
use locket::schema::{Name, Report};
use locket::{Command, Process, Topic, sleep};

use crate::files::masked;

const CHECK: &str = "locket-backup-check";

/// The directory with a file of the output of each job.
const LOGS: &str = "/var/log/locket";

const PERIOD: Duration = Duration::from_secs(60);

/// Publishes how each job ended, for as long as the component runs.
pub(crate) async fn publishing(host: Name) -> Infallible {
    loop {
        for job in [JOB, CHECK] {
            if let Err(error) = publish(&host, job).await {
                eprintln!(
                    "failed to publish how `{job}` ended: {}",
                    Report::new(&error)
                );
            }
        }
        sleep(PERIOD).await;
    }
}

/// Publishes a failure of `job` once for each run, and once that it runs again. The count of the runs begins
/// again as the Mac starts, so a failure in the run that has the count of the last one told is not told.
async fn publish(host: &Name, job: &str) -> Result<()> {
    let service = format!("system/org.nixos.{job}");
    let print = Command::new("launchctl", ["print".to_owned(), service]);
    // A Mac that has no backup has no such job.
    let Ok(printed) = Process::output(print).await else {
        return Ok(());
    };
    let printed = String::from_utf8_lossy(&printed);
    let runs = property(&printed, "runs").unwrap_or("0");
    let ended = unit(&printed);
    if runs == "0" || ended == Unit::Active {
        return Ok(());
    }
    let written = last(&format!("{job}.log")).await?;
    let topic = Topic::<Failure>::new();
    let known = topic.get(&format!("{host}/{job}")).await?;
    let known = known.and_then(|known| known.value);
    let event = |result, times, lines| Failure {
        host: host.clone(),
        unit: job.to_owned(),
        result,
        times,
        lines,
        cursor: runs.to_owned(),
    };
    if let Unit::Failed(result) = ended {
        let told = known.is_some_and(|known| known.cursor == runs && !known.recovered());
        if !told {
            topic.set(&event(result, 1, written)).await?;
        }
        return Ok(());
    }
    if known.is_some_and(|known| !known.recovered()) {
        let recovered = event(SUCCESS.to_owned(), 0, String::new());
        topic.set(&recovered).await?;
    }
    crate::backup::publish(&written).await
}

/// Returns the last lines of the file `name` in [`LOGS`], with the host's secrets masked, and none if there
/// is no such file.
async fn last(name: &str) -> Result<String> {
    let written = locket::filesystem::read(LOGS, name).await?;
    let written = String::from_utf8_lossy(written.as_deref().unwrap_or_default());
    Ok(masked(&tail(written.lines())).await)
}

/// How a launchd job is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unit {
    Inactive,
    Active,
    /// Its last run failed, for this reason of launchd's.
    Failed(String),
}

/// Returns the state of the job that `launchctl print` describes. It is active from when it has a
/// process, which is before launchd says that it is running.
fn unit(printed: &str) -> Unit {
    if property(printed, "pid").is_some() {
        return Unit::Active;
    }
    match property(printed, "last exit code") {
        None | Some("0" | "(never exited)") => Unit::Inactive,
        Some(code) => Unit::Failed(format!("exit code {code}")),
    }
}

/// Returns the property `name` of the job that `launchctl print` describes.
fn property<'a>(printed: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = printed.lines();
    lines.find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(" = "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_has_failed_once_it_runs_no_more_and_did_not_exit_with_0() {
        let printed = |runs: u32, pid: &str, code: &str| {
            let state = if pid.is_empty() {
                "not running"
            } else {
                "running"
            };
            let job = format!(
                "system/org.nixos.locket-backup = {{\n\tactive count = 0\n\tstate = {state}\n\n\t\
                 program = /bin/sh\n\truns = {runs}\n{pid}\tlast exit code = {code}\n}}\n"
            );
            (unit(&job), property(&job, "runs").map(str::to_owned))
        };
        let failed = |code: &str| Unit::Failed(format!("exit code {code}"));
        for (runs, pid, code, expected) in [
            (0, "", "(never exited)", Unit::Inactive),
            (1, "\tpid = 75022\n", "(never exited)", Unit::Active),
            (13, "\tpid = 75022\n", "1", Unit::Active),
            (13, "", "0", Unit::Inactive),
            (13, "", "1", failed("1")),
            (13, "", "78: EX_CONFIG", failed("78: EX_CONFIG")),
            (13, "", "-15", failed("-15")),
        ] {
            assert_eq!(
                printed(runs, pid, code),
                (expected, Some(runs.to_string())),
                "{code}"
            );
        }
    }
}
