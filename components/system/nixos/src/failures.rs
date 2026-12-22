//! The failures of the host's units, which systemd records in the journal, as the events of
//! `locket.failure.v1`.
//!
//! systemd writes a record with the message id [`MESSAGE`] each time a unit fails. Once in each
//! [`PERIOD`], the component reads the records after the last one it published, and publishes the
//! newest of each unit, with how many there were and the last lines that run of the unit wrote. A
//! unit that fails over and over thus takes one event in each period. Each event carries the
//! cursor of its record, so a component that starts again continues after the newest cursor its
//! host has published, and one that has published none starts at the host's boot.
//!
//! A login's unit fails where the program that its user runs does, which is no failure of the host's.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;

use locket::schema::nix::tail;
use locket::schema::programs::LOGIN;
use locket::schema::service::{Failure, MESSAGE};
use locket::schema::{Name, Report, setting::HOST};
use locket::{Command, Process, Topic, setting, sleep};
use serde::Deserialize;
use system::Result;

/// The program that reads the journal.
const JOURNALCTL: &str = "journalctl";

/// The time from one reading of the journal to the next.
const PERIOD: Duration = Duration::from_secs(60);

/// The fields of a record that a [`Failure`] is made from, as `journalctl` names them.
#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Record {
    #[serde(rename = "__CURSOR")]
    cursor: String,
    #[serde(rename = "UNIT")]
    unit: String,
    #[serde(rename = "UNIT_RESULT")]
    result: String,
    /// The run of the unit that failed, which its own lines carry too.
    #[serde(rename = "INVOCATION_ID")]
    invocation: String,
}

/// The newest record of a unit among those read, and how many there were.
#[derive(Debug, PartialEq, Eq)]
struct Failed {
    record: Record,
    times: u32,
}

/// Publishes the failures of the host's units for as long as the component runs. A round that
/// fails is written to standard error, and the next reads the same records again.
pub(crate) async fn publishing() -> Infallible {
    loop {
        if let Err(error) = publish().await {
            eprintln!(
                "failed to read the failures of units: {}",
                Report::new(&error)
            );
        }
        sleep(PERIOD).await;
    }
}

/// Publishes each unit's failure after the newest that the host has published, in the order of
/// their records, so that the newest event always has the newest cursor.
///
/// # Errors
///
/// Returns the errors of the setting [`HOST`], of the database and of `journalctl`.
async fn publish() -> Result<()> {
    let host: Name = setting(HOST)?;
    let topic = Topic::<Failure>::new();
    let published = topic.follow().await?;
    let newest = (published.table().iter())
        .filter_map(|(_, event)| Some((event.position, event.value.as_ref()?)))
        .filter(|(_, failure)| failure.host == host)
        .max_by_key(|(position, _)| *position);
    let cursor = newest.map(|(_, failure)| failure.cursor.as_str());
    let read = Process::output(records(cursor)).await?;
    for Failed { record, times } in failed(&String::from_utf8_lossy(&read)) {
        let lines = Process::output(lines(&record.invocation)).await?;
        let failure = Failure {
            host: host.clone(),
            unit: record.unit,
            result: record.result,
            times,
            lines: tail(String::from_utf8_lossy(&lines).lines()),
            cursor: record.cursor,
        };
        topic.set(&failure).await?;
    }
    Ok(())
}

/// Returns the command that prints systemd's records of failed units, each as JSON on a line of
/// its own: those after `cursor`, or those of the host's boot if it is `None`. Only systemd, the
/// process 1, is believed.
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

/// Returns the command that prints the lines that the run `invocation` of a unit wrote.
fn lines(invocation: &str) -> Command {
    let run = format!("_SYSTEMD_INVOCATION_ID={invocation}");
    Command::new(JOURNALCTL, ["--quiet", "--output=cat", "--lines=100", &run])
}

/// Returns the newest record of each unit in `read`, with how many it has there, in the order of
/// the records. A login's unit is left out, and so is a record of anything but a system unit, such as
/// a user's, which has no `UNIT`.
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns a line of `journalctl` for the failure of `unit` at `cursor`.
    fn line(unit: &str, cursor: u32) -> String {
        format!(
            r#"{{"__CURSOR":"i={cursor}","_BOOT_ID":"b","UNIT":"{unit}","UNIT_RESULT":"exit-code","INVOCATION_ID":"run-{cursor}"}}"#
        )
    }

    #[test]
    fn a_unit_that_fails_over_and_over_is_one_failure_with_its_count() {
        let read = [
            line("sync.service", 1),
            line("mail.service", 2),
            line("sync.service", 3),
        ];
        let failed: Vec<(String, u32, String)> = failed(&read.join("\n"))
            .into_iter()
            .map(|failed| (failed.record.unit, failed.times, failed.record.cursor))
            .collect();
        assert_eq!(
            failed,
            [
                ("mail.service".to_owned(), 1, "i=2".to_owned()),
                ("sync.service".to_owned(), 2, "i=3".to_owned()),
            ]
        );
    }

    #[test]
    fn a_record_without_a_system_unit_is_left_out() {
        let user = r#"{"__CURSOR":"i=1","USER_UNIT":"sync.service","UNIT_RESULT":"timeout","INVOCATION_ID":"r"}"#;
        assert_eq!(failed(&format!("{user}\nnot json\n")), []);
    }

    #[test]
    fn a_program_of_a_users_is_no_unit_of_the_hosts() {
        let read = [
            line(&format!("{LOGIN}7-0.service"), 1),
            line("run-p7-i8.service", 2),
        ];
        let failed = failed(&read.join("\n")).into_iter();
        let units: Vec<String> = failed.map(|failed| failed.record.unit).collect();
        assert_eq!(units, ["run-p7-i8.service"]);
    }

    #[test]
    fn the_journal_is_read_after_the_cursor_or_from_the_boot() {
        assert!(records(None).arguments.contains(&"--boot".to_owned()));
        let after = records(Some("s=1;i=2")).arguments;
        assert!(after.contains(&"--after-cursor=s=1;i=2".to_owned()));
        assert!(after.contains(&"_PID=1".to_owned()));
    }
}
