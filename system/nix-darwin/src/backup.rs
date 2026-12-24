//! How the jobs of the Mac's backup ended (`nix/modules/backup/darwin.nix`), as the events of
//! `locket.failure.v1` and `locket.backup.v1`: launchd counts the runs of each since the Mac started, and
//! knows how the last one exited, and the job writes the output of that one to its file in
//! [`LOGS`](host::log::LOGS).

use std::convert::Infallible;
use std::time::Duration;

use host::{Result, Unit};
use locket::schema::backup::JOB;
use locket::schema::service::{Failure, SUCCESS};
use locket::schema::{Name, Report};
use locket::{Command, Process, Topic, sleep};

use crate::{LAUNCHCTL, switch};

const CHECK: &str = "locket-backup-check";

const PERIOD: Duration = Duration::from_secs(60);

/// Publishes how each job ended, for as long as the component runs.
pub(crate) async fn publishing(host: &Name) -> Infallible {
    loop {
        for job in [JOB, CHECK] {
            if let Err(error) = publish(host, job).await {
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
    let print = Command::new(LAUNCHCTL, ["print".to_owned(), service]);
    // A Mac that has no backup has no such job.
    let Ok(printed) = Process::output(print).await else {
        return Ok(());
    };
    let printed = String::from_utf8_lossy(&printed);
    let runs = switch::property(&printed, "runs").unwrap_or("0");
    let ended = switch::job(&printed);
    if runs == "0" || ended == Unit::Active {
        return Ok(());
    }
    let written = host::log::last(&format!("{job}.log")).await?;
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
    host::backup::publish(&written).await
}
