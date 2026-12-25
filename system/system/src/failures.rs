//! What the journal says of the host's units: their failures, which systemd writes with the message id
//! [`MESSAGE`], as the events of `locket.failure.v2`, and the host's newest backup. Each failure carries the
//! cursor of its record, so the component reads on after the newest that its host has published, and at
//! first from the boot.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use host::Result;
use locket::schema::backup::JOB;
use locket::schema::database::Position;
use locket::schema::nix::tail;
use locket::schema::programs::LOGIN;
use locket::schema::service::{Failure, MESSAGE, STARTED, SUCCESS};
use locket::schema::{Event as _, Name, Report, declaration, setting::HOST};
use locket::{Command, Process, Topic, setting, sleep};
use serde::Deserialize;

use crate::files::masked;

const JOURNALCTL: &str = "journalctl";

const PERIOD: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Record {
    #[serde(rename = "__CURSOR")]
    cursor: String,
    #[serde(rename = "UNIT")]
    unit: String,
    #[serde(rename = "UNIT_RESULT")]
    result: String,
    /// The run that failed, which the unit's own lines carry too.
    #[serde(rename = "INVOCATION_ID")]
    invocation: String,
}

#[derive(Debug, Deserialize)]
struct Run {
    #[serde(rename = "INVOCATION_ID")]
    invocation: String,
}

#[derive(Debug, PartialEq, Eq)]
struct Failed {
    record: Record,
    times: u32,
}

/// Publishes the failures of the host's units, and its backups, for as long as the component runs. A round
/// that fails published nothing past what it did, so the next reads the rest again.
pub(crate) async fn publishing() -> Infallible {
    loop {
        if let Err(error) = publish().await {
            eprintln!(
                "failed to read the failures of units: {}",
                Report::new(&error)
            );
        }
        if let Err(error) = backed_up().await {
            eprintln!("failed to publish the backup: {}", Report::new(&error));
        }
        sleep(PERIOD).await;
    }
}

/// Publishes the newest failure of each unit since the last round, with how many there were, in the
/// order of the records, so that the newest event has the newest cursor. Then it publishes each
/// unit that failed in an earlier round and has started since. What is [`expired`] is deleted.
async fn publish() -> Result<()> {
    let host: Name = setting(HOST)?;
    let topic = Topic::<Failure>::new();
    let published = topic.follow().await?;
    let mut known: Vec<(Position, u64, Failure)> = (published.table().iter())
        .filter_map(|(_, event)| Some((event.position, event.time, event.value.clone()?)))
        .filter(|(.., failure)| failure.host == host)
        .collect();
    known.sort_by_key(|(position, ..)| *position);
    let mut cursor = known.last().map(|(.., failure)| failure.cursor.clone());
    let time = |(_, millis, _): &_| UNIX_EPOCH + Duration::from_millis(*millis);
    let times: Vec<SystemTime> = known.iter().map(time).collect();
    for (.., failure) in known.drain(..expired(&times, SystemTime::now())) {
        let key = failure.key().expect("a failure has a key");
        topic.delete(&key).await?;
    }
    let read = Process::output(records(cursor.as_deref())).await?;
    let failed = failed(&String::from_utf8_lossy(&read));
    let again = |failure: &Failure| failed.iter().any(|new| new.record.unit == failure.unit);
    known.retain(|(.., failure)| !failure.recovered() && !again(failure));
    for Failed { record, times } in failed {
        let lines = Process::output(lines(&record.invocation)).await?;
        let failure = Failure {
            host: host.clone(),
            unit: record.unit,
            result: record.result,
            times,
            lines: masked(&tail(String::from_utf8_lossy(&lines).lines())).await,
            cursor: record.cursor,
        };
        topic.set(&failure).await?;
        cursor = Some(failure.cursor);
    }
    for (.., failure) in known {
        let read = Process::output(since(&failure)).await?;
        if !ran(&String::from_utf8_lossy(&read)) {
            continue;
        }
        let recovered = Failure {
            result: SUCCESS.to_owned(),
            times: 0,
            lines: String::new(),
            cursor: cursor.clone().unwrap_or(failure.cursor),
            ..failure
        };
        topic.set(&recovered).await?;
    }
    Ok(())
}

/// Returns how many of a host's events, of the times `times` in the order of the log, are older than
/// [`declaration::PERIOD`]. The newest is never one of them: its cursor is where the host reads on.
fn expired(times: &[SystemTime], now: SystemTime) -> usize {
    let older = times.split_last().map_or(times, |(_, older)| older);
    let period = Duration::from_secs(declaration::PERIOD);
    older.partition_point(|time| *time + period < now)
}

async fn backed_up() -> Result<()> {
    let unit = format!("_SYSTEMD_UNIT={JOB}.service");
    let newest = ["--quiet", "--output=cat", "--lines=1", &unit];
    let written = Process::output(Command::new(JOURNALCTL, newest)).await?;
    crate::backup::publish(&String::from_utf8_lossy(&written)).await
}

/// Returns the command that prints the record of each unit that failed after `cursor`, or since the
/// boot. Only systemd, the process 1, is believed.
fn records(cursor: Option<&str>) -> Command {
    let from = cursor.map_or_else(
        || "--boot".to_owned(),
        |cursor| format!("--after-cursor={cursor}"),
    );
    let message = format!("MESSAGE_ID={MESSAGE}");
    let fields = "--output-fields=UNIT,UNIT_RESULT,INVOCATION_ID";
    let options = [
        "--quiet",
        "--output=json",
        fields,
        &from,
        "_PID=1",
        &message,
    ];
    Command::new(JOURNALCTL, options)
}

/// Returns the command that prints the record of `failure`, and then those of its unit's failures
/// and starts.
fn since(failure: &Failure) -> Command {
    let options = [
        "--quiet".to_owned(),
        "--output=json".to_owned(),
        "--output-fields=INVOCATION_ID".to_owned(),
        format!("--cursor={}", failure.cursor),
        "_PID=1".to_owned(),
        format!("MESSAGE_ID={MESSAGE}"),
        format!("MESSAGE_ID={STARTED}"),
        format!("UNIT={}", failure.unit),
    ];
    Command::new(JOURNALCTL, options)
}

fn lines(invocation: &str) -> Command {
    let run = format!("_SYSTEMD_INVOCATION_ID={invocation}");
    Command::new(JOURNALCTL, ["--quiet", "--output=cat", "--lines=100", &run])
}

/// Returns the newest record of each unit in `read`, in the order of the records. A user's unit has
/// no `UNIT`, and a login's fails where the program that its user runs does: neither is the host's.
fn failed(read: &str) -> Vec<Failed> {
    let mut units: BTreeMap<String, (usize, Failed)> = BTreeMap::new();
    for (at, line) in read.lines().enumerate() {
        let Ok(record) = serde_json::from_str::<Record>(line) else {
            continue;
        };
        if record.unit.starts_with(LOGIN) {
            continue;
        }
        let unit = record.unit.clone();
        let times = units.get(&unit).map_or(0, |(_, failed)| failed.times) + 1;
        units.insert(unit, (at, Failed { record, times }));
    }
    let mut failed: Vec<(usize, Failed)> = units.into_values().collect();
    failed.sort_by_key(|(at, _)| *at);
    failed.into_iter().map(|(_, failed)| failed).collect()
}

/// Returns whether a unit has run again since its failure, the first record of `read`. A start that
/// is skipped carries no run, or still the one before it.
fn ran(read: &str) -> bool {
    let runs = read
        .lines()
        .filter_map(|line| serde_json::from_str::<Run>(line).ok());
    let mut runs = runs.map(|run| run.invocation).filter(|run| !run.is_empty());
    let failed = runs.next();
    runs.any(|run| Some(run) != failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_goes_after_thirty_days_unless_it_is_the_newest() {
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        let count = |ages: &[u32]| {
            let now = UNIX_EPOCH + 100 * DAY;
            let times: Vec<SystemTime> = ages.iter().map(|age| now - *age * DAY).collect();
            expired(&times, now)
        };
        assert_eq!(count(&[]), 0);
        assert_eq!(count(&[60]), 0);
        assert_eq!(count(&[60, 31]), 1);
        assert_eq!(count(&[60, 31, 29, 1]), 2);
        assert_eq!(count(&[30, 29]), 0);
    }
}
