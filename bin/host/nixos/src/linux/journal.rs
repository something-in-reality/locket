//! [`Journal`]: the host forwards the journal entries of belmont's units to the `diagnostic` topic.
//!
//! It follows the journal with `journalctl --output=json --follow` after the cursor it saved, as
//! Vector's journald source does, appends a `Diagnostic` for each entry, and saves the entry's
//! cursor once the append returns, so a restarted process resumes after the last entry the log
//! holds. An append the log refuses, as it refuses every host the newest `Declaration` does not
//! name, waits for the next `Declaration` and is sent again, so the journal waits in its place.
//! Forwarding logs nothing per entry, and neither does the log's service per append, so the topic
//! holds what belmont logs and nothing it causes itself.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{Context as _, Result, bail};
use jiff::Timestamp;
use log::{Log, Writer};
use protocol::{Diagnostic, Priority};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

use super::Declarations;

/// The journal matches of belmont's units: the host process and the transient unit a switch runs
/// as.
pub(crate) const UNITS: [&str; 2] = ["--unit=belmont.service", "--unit=belmont-switch.service"];

/// The forwarder: the journal matches it follows, the file it saves its cursor in, its writer of
/// `Diagnostic`, and the journal time of the newest entry the log holds.
#[derive(Debug)]
pub(crate) struct Journal {
    matches: Vec<String>,
    cursor: PathBuf,
    writer: Writer<Diagnostic>,
    forwarded: watch::Sender<Timestamp>,
}

impl Journal {
    /// Returns the forwarder of the entries `matches` select, as `journalctl` reads its match
    /// arguments, appending to `log` and saving its cursor in `cursor`; and the journal time of
    /// the newest entry it has forwarded, which starts at the time it is made.
    pub(crate) fn new(
        matches: impl IntoIterator<Item = impl Into<String>>,
        cursor: PathBuf,
        log: &Log,
    ) -> (Journal, watch::Receiver<Timestamp>) {
        let (forwarded, receiver) = watch::channel(Timestamp::now());
        let journal = Journal {
            matches: matches.into_iter().map(Into::into).collect(),
            cursor,
            writer: log.writer(),
            forwarded,
        };
        (journal, receiver)
    }

    /// Follows the journal from the saved cursor, or from its first entry, and appends each entry,
    /// sending an append the log refuses again on each change of `declarations`.
    ///
    /// # Errors
    ///
    /// `journalctl` failing to start or ending, an entry it writes failing to parse, an append
    /// failing otherwise, the declaration fold ending, and the cursor failing to save.
    pub(crate) async fn run(mut self, mut declarations: Declarations) -> Result<Infallible> {
        let mut command = Command::new("journalctl");
        command
            .args(["--output=json", "--all", "--follow", "--lines=all"])
            .args(&self.matches)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        match fs_err::read_to_string(&self.cursor) {
            Ok(cursor) => {
                command.arg(format!("--after-cursor={}", cursor.trim()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let mut journalctl = command.spawn().context("starting journalctl")?;
        let stdout = journalctl.stdout.take().context("journalctl's output")?;
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await? {
            let entry: Entry = serde_json::from_str(&line)
                .with_context(|| format!("reading a journal entry from {line}"))?;
            let (cursor, diagnostic) = entry.diagnostic()?;
            while let Err(error) = self.writer.append(&diagnostic).await {
                match error {
                    log::Error::Refused { .. } => declarations
                        .changed()
                        .await
                        .context("the declaration fold ended")?,
                    error => return Err(error.into()),
                }
            }
            self.save(&cursor)?;
            self.forwarded.send_replace(diagnostic.time);
        }
        let status = journalctl.wait().await?;
        bail!("journalctl ended with {status}")
    }

    /// Saves `cursor`, replacing the file whole.
    fn save(&self, cursor: &str) -> Result<()> {
        let dir = self.cursor.parent().context("the cursor's directory")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(cursor.as_bytes())?;
        file.persist(&self.cursor)?;
        Ok(())
    }
}

/// One entry as `journalctl --output=json` writes it: each field by name, a string, an array of
/// bytes when the value is not printable text, or an array of either when the field repeats.
#[derive(Debug, Deserialize)]
struct Entry(BTreeMap<String, Value>);

impl Entry {
    /// Returns the field `name` as text: a repeated field's last value, and bytes decoded lossily.
    fn text(&self, name: &str) -> Option<String> {
        fn text(value: &Value) -> Option<String> {
            match value {
                Value::String(text) => Some(text.clone()),
                Value::Array(values) if values.iter().all(Value::is_u64) => {
                    let bytes: Vec<u8> = values
                        .iter()
                        .filter_map(Value::as_u64)
                        .filter_map(|byte| u8::try_from(byte).ok())
                        .collect();
                    Some(String::from_utf8_lossy(&bytes).into_owned())
                }
                Value::Array(values) => values.last().and_then(text),
                _ => None,
            }
        }
        self.0.get(name).and_then(text)
    }

    /// Returns the entry's cursor and its `Diagnostic`: the unit it is of, `UNIT` for systemd's
    /// own entries about the unit and `_SYSTEMD_UNIT` otherwise; its priority, informational when
    /// it states none; its time; and its message, followed by each field of the event as
    /// `tracing-journald` writes them, `F_<NAME>`, as ` <name>=<value>` in the order of the names.
    fn diagnostic(&self) -> Result<(String, Diagnostic)> {
        let cursor = self.text("__CURSOR").context("an entry's cursor")?;
        let time = self
            .text("__REALTIME_TIMESTAMP")
            .and_then(|time| time.parse().ok())
            .and_then(|time| Timestamp::from_microsecond(time).ok())
            .context("an entry's time")?;
        let priority = self
            .text("PRIORITY")
            .and_then(|priority| priority.parse().ok())
            .and_then(Priority::from_repr)
            .unwrap_or(Priority::Informational);
        let unit = self
            .text("UNIT")
            .or_else(|| self.text("_SYSTEMD_UNIT"))
            .unwrap_or_default();
        let mut message = self.text("MESSAGE").unwrap_or_default();
        for name in self.0.keys() {
            if let Some(field) = name.strip_prefix("F_")
                && let Some(value) = self.text(name)
            {
                message.push_str(&format!(" {}={value}", field.to_lowercase()));
            }
        }
        let diagnostic = Diagnostic {
            unit,
            priority,
            time,
            message,
        };
        Ok((cursor, diagnostic))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use identity::{EndpointId, SecretKey};
    use log::Record;
    use log::server::Server;

    use super::*;

    // An entry of the host process, as `journalctl --output=json` wrote it on a NixOS host, reads
    // as its unit, priority, time and message with the event's fields; systemd's entry about the
    // unit names the unit it is about.
    #[test]
    fn entries_read_as_diagnostics() {
        let process = r#"{"__CURSOR":"s=1;i=2","__REALTIME_TIMESTAMP":"1794994200123456","PRIORITY":"4","_SYSTEMD_UNIT":"belmont.service","SYSLOG_IDENTIFIER":"belmont-nixos","MESSAGE":"building","F_HOST":"fade","F_ERROR":"exit 1","TARGET":"belmont_nixos","CODE_LINE":"155"}"#;
        let entry: Entry = serde_json::from_str(process).expect("an entry");
        let (cursor, diagnostic) = entry.diagnostic().expect("a diagnostic");
        assert_eq!(cursor, "s=1;i=2");
        assert_eq!(
            diagnostic,
            Diagnostic {
                unit: "belmont.service".into(),
                priority: Priority::Warning,
                time: "2026-11-18T09:30:00.123456Z".parse().expect("a time"),
                message: "building error=exit 1 host=fade".into(),
            }
        );

        let systemd = r#"{"__CURSOR":"s=1;i=3","__REALTIME_TIMESTAMP":"1794994200123457","PRIORITY":"6","_SYSTEMD_UNIT":"init.scope","UNIT":"belmont-switch.service","MESSAGE":[102,97,105,108,101,100]}"#;
        let entry: Entry = serde_json::from_str(systemd).expect("an entry");
        let (_, diagnostic) = entry.diagnostic().expect("a diagnostic");
        assert_eq!(diagnostic.unit, "belmont-switch.service");
        assert_eq!(diagnostic.message, "failed");
    }

    /// Writes `messages` to the journal under the identifier `identifier`.
    async fn write(identifier: &str, messages: &[&str]) {
        let mut cat = Command::new("systemd-cat")
            .args(["--identifier", identifier])
            .stdin(Stdio::piped())
            .spawn()
            .expect("systemd-cat");
        let mut input = cat.stdin.take().expect("its input");
        tokio::io::AsyncWriteExt::write_all(&mut input, (messages.join("\n") + "\n").as_bytes())
            .await
            .expect("writing to systemd-cat");
        drop(input);
        assert!(cat.wait().await.expect("systemd-cat's exit").success());
    }

    /// Runs a forwarder of `identifier`'s entries until the log holds `count` diagnostics and two
    /// seconds more, then stops it, as a restart of the process does; returns each diagnostic's
    /// message.
    async fn forward(log: &Log, identifier: &str, cursor: &Path, count: usize) -> Vec<String> {
        let matches = [format!("SYSLOG_IDENTIFIER={identifier}")];
        let (journal, _) = Journal::new(matches, cursor.to_owned(), log);
        let (_declared, declarations) = watch::channel(None);
        let forwarding = tokio::spawn(journal.run(declarations));
        let mut folded = log
            .fold(Vec::<Record<Diagnostic>>::push)
            .await
            .expect("the fold");
        let held = folded.wait_for(|records| records.len() >= count);
        tokio::time::timeout(Duration::from_secs(30), held)
            .await
            .expect("the diagnostics within 30 s")
            .expect("the fold");
        tokio::time::sleep(Duration::from_secs(2)).await;
        forwarding.abort();
        assert!(forwarding.await.is_err_and(|error| error.is_cancelled()));
        folded
            .borrow()
            .iter()
            .map(|record| record.payload.message.clone())
            .collect()
    }

    // A forwarder appends each entry once, and a forwarder started again after it resumes after
    // the last entry the log holds: the log holds every entry once, in the journal's order.
    #[tokio::test]
    #[ignore = "writes to the journal with systemd-cat and follows it with journalctl"]
    async fn forwarder_resumes_from_its_cursor() {
        let state = tempfile::tempdir().expect("a directory");
        let server =
            Server::open(state.path().join("log"), |_: &EndpointId, _: &str| true).expect("a log");
        let log = server.client(SecretKey::from_bytes(&[7; 32]).public());
        let identifier = format!("belmont-test-{}", Timestamp::now().as_nanosecond());
        let cursor = state.path().join("cursor");

        write(&identifier, &["one", "two", "three"]).await;
        let first = forward(&log, &identifier, &cursor, 3).await;
        assert_eq!(first, ["one", "two", "three"]);

        write(&identifier, &["four", "five"]).await;
        let second = forward(&log, &identifier, &cursor, 5).await;
        assert_eq!(second, ["one", "two", "three", "four", "five"]);
    }

    // An entry the log refuses, as it refuses a host no `Declaration` names, waits, and is
    // appended once a new `Declaration` arrives and the log takes it.
    #[tokio::test]
    #[ignore = "writes to the journal with systemd-cat and follows it with journalctl"]
    async fn refused_entry_waits_for_the_next_declaration() {
        let state = tempfile::tempdir().expect("a directory");
        let authorized = Arc::new(AtomicBool::new(false));
        let writes = {
            let authorized = Arc::clone(&authorized);
            move |_: &EndpointId, _: &str| authorized.load(Ordering::SeqCst)
        };
        let server = Server::open(state.path().join("log"), writes).expect("a log");
        let log = server.client(SecretKey::from_bytes(&[7; 32]).public());
        let identifier = format!("belmont-test-{}", Timestamp::now().as_nanosecond());
        write(&identifier, &["refused"]).await;

        let matches = [format!("SYSLOG_IDENTIFIER={identifier}")];
        let (journal, _) = Journal::new(matches, state.path().join("cursor"), &log);
        let (declared, declarations) = watch::channel(None);
        let forwarding = tokio::spawn(journal.run(declarations));
        let mut folded = log
            .fold(Vec::<Record<Diagnostic>>::push)
            .await
            .expect("the fold");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(folded.borrow().is_empty());
        assert!(!forwarding.is_finished(), "the forwarder waits");

        authorized.store(true, Ordering::SeqCst);
        declared.send_replace(None);
        let held = folded.wait_for(|records| !records.is_empty());
        tokio::time::timeout(Duration::from_secs(30), held)
            .await
            .expect("the diagnostic within 30 s")
            .expect("the fold");
        assert_eq!(folded.borrow()[0].payload.message, "refused");
        forwarding.abort();
    }
}
