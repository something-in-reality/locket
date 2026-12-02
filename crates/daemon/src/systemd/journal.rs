//! [`Journal`]: the host forwards the journal entries of locket's units to the `diagnostic` topic.
//!
//! It follows the journal with `journalctl --output=json --follow` after the cursor it saved, as
//! Vector's journald source does, appends a `Diagnostic` for each entry, the entries the journal
//! has yielded together in one burst, and saves the cursor of the last entry stored once the log
//! answers, so a restarted process resumes after the last entry the log holds. An append the log
//! refuses, as it refuses every host the newest `Declaration` does not name, waits for the log's
//! folds to change, as a new `Declaration` changes them, and is sent again with the entries after
//! it, so the journal waits in its place.
//! An append the log fails to answer within its bound is sent again at once, and logs nothing:
//! the folds log that the log is away, and an entry for each attempt would be forwarded in turn.
//! The forwarder appends only where a cursor can be saved, as `systemd-journal-upload` checks its
//! state file before it uploads and ends when a save fails: it writes beside the cursor's file
//! before its first append, and a cursor that fails to save, as on a full disk, stops the
//! forwarding, which logs that once and writes again on a backoff. The next burst is appended
//! once the cursor of the one before is saved, so an entry is appended once however long the disk
//! stays full and however often the process restarts meanwhile. The line that says forwarding
//! has stopped is also appended as a `Diagnostic` of its own, which needs no cursor, so the
//! cluster reads why this host's journal has gone quiet; a restart while the cursor still fails
//! to save appends it again.
//! An entry longer than [`ENTRY`] is skipped and logged in its place. Forwarding logs nothing
//! else per entry, and neither does the log's server per append, so the topic holds what locket
//! logs and nothing it causes itself.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use backon::{BackoffBuilder as _, ExponentialBuilder};
use futures_util::StreamExt as _;
use jiff::Timestamp;
use log::{Log, Writer};
use protocol::{Diagnostic, Folds, Priority};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncRead;
use tokio::process::Command;
use tokio_util::codec::{FramedRead, LinesCodec};
use tracing::{info, warn};

use super::UNIT;

/// The longest line of `journalctl`'s output the forwarder appends as an entry: above the 48 KiB
/// journald's `LineMax=` gives a line of a unit's output, with the entry's other fields, and
/// below the 16 MiB one message of the log's protocol carries.
const ENTRY: usize = 1 << 20;

/// The most entries one burst appends: the most the log's store commits as one group.
const BATCH: usize = 256;

/// The waits before each further write of a cursor that failed to save: from 1 s, doubling up to
/// a minute, without end.
const SAVE: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_mins(1))
    .without_max_times();

/// What the forwarder says when a cursor fails to save.
const STOPPED: &str = "failed to save the journal cursor; forwarding stopped";

/// The forwarder: the journal matches it follows, the file it saves its cursor in, and its
/// writer of `Diagnostic`.
#[derive(Debug)]
pub(crate) struct Journal {
    matches: Vec<String>,
    cursor: PathBuf,
    writer: Writer<Diagnostic>,
}

impl Journal {
    /// Returns the forwarder of the entries `matches` select, as `journalctl` reads its match
    /// arguments, appending to `log` and saving its cursor in `cursor`.
    pub(crate) fn new(
        matches: impl IntoIterator<Item = impl Into<String>>,
        cursor: PathBuf,
        log: &Log,
    ) -> Journal {
        Journal {
            matches: matches.into_iter().map(Into::into).collect(),
            cursor,
            writer: log.writer(),
        }
    }

    /// Follows the journal from the saved cursor, or from its first entry, and forwards its
    /// entries ([`Journal::forward`]).
    ///
    /// # Errors
    ///
    /// `journalctl` failing to start or ending, an entry it writes failing to parse, an append
    /// failing other than by a refusal or the log's bound, and a fold ending.
    pub(crate) async fn run(mut self, mut folds: Folds) -> Result<Infallible> {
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
        let mut journalctl = command.spawn().context("failed to start journalctl")?;
        let stdout = journalctl
            .stdout
            .take()
            .context("journalctl output not found")?;
        self.forward(stdout, &mut folds).await?;
        let status = journalctl.wait().await?;
        bail!("journalctl exited with {status}")
    }

    /// Appends the entries `journal` yields, one JSON object a line, until it ends, once the
    /// cursor's directory takes a write: the entries it has yielded together go to the log
    /// together, and the cursor of the last one stored is saved once the log answers, before the
    /// next burst is appended ([`Journal::save`]). An append the log refuses waits for the next
    /// change of `folds`, and it and the entries after it are sent again; so is an append
    /// the log fails to answer, at once. A line longer than [`ENTRY`] is skipped, and logged in
    /// its place.
    async fn forward(&mut self, journal: impl AsyncRead + Unpin, folds: &mut Folds) -> Result<()> {
        self.save(None).await;
        let mut yielded = FramedRead::new(journal, LinesCodec::new()).ready_chunks(BATCH);
        while let Some(lines) = yielded.next().await {
            let mut entries = Vec::with_capacity(lines.len());
            for line in lines {
                let line = line?;
                if line.len() > ENTRY {
                    warn!(
                        length = line.len(),
                        bound = ENTRY,
                        "skipping a journal entry longer than the bound"
                    );
                    continue;
                }
                let entry: Entry = serde_json::from_str(&line)
                    .with_context(|| format!("invalid journal entry `{line}`"))?;
                entries.push(entry.diagnostic()?);
            }
            let mut pending = entries.as_slice();
            while !pending.is_empty() {
                let diagnostics = pending.iter().map(|(_, diagnostic)| diagnostic);
                let appended = self.writer.append_all(diagnostics).await;
                let stored = appended.iter().take_while(|stored| stored.is_ok()).count();
                if let Some((cursor, _)) = stored.checked_sub(1).map(|at| &pending[at]) {
                    self.save(Some(cursor)).await;
                }
                pending = &pending[stored..];
                match appended.into_iter().nth(stored) {
                    None | Some(Ok(_)) => {}
                    Some(Err(error)) if error.is_timeout() => {}
                    Some(Err(error)) if error.is_refused() => {
                        folds.changed().await.context("log stream ended")?;
                    }
                    Some(Err(error)) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    /// Saves `cursor`, or with none writes what a save would beside the cursor's file, and
    /// returns once that is written. While the write fails, as on a full disk, writes again on
    /// [`SAVE`]'s waits, and says once that forwarding has stopped, in the journal and in a
    /// `Diagnostic` appended as it is, and once in the journal that it resumes.
    async fn save(&mut self, cursor: Option<&str>) {
        let mut waits = SAVE.build();
        let mut stopped = false;
        while let Err(error) = self.write(cursor) {
            if !stopped {
                let error = format!("{error:#}");
                warn!(error, "{STOPPED}");
                let said = Diagnostic {
                    unit: UNIT.to_owned(),
                    priority: Priority::Warning,
                    time: Timestamp::now(),
                    message: format!("{STOPPED} error={error}"),
                };
                self.writer.append(&said).await.ok();
                stopped = true;
            }
            tokio::time::sleep(waits.next().expect("the backoff has no limit")).await;
        }
        if stopped {
            info!("saved the journal cursor; forwarding resumed");
        }
    }

    /// Writes `cursor` as the cursor's file, whole, or with none as many bytes as one holds to an
    /// unnamed file in its directory.
    fn write(&self, cursor: Option<&str>) -> Result<()> {
        match cursor {
            Some(cursor) => {
                identity::file::write(&self.cursor, 0o600, |file| {
                    file.write_all(cursor.as_bytes())
                })?;
            }
            None => {
                let dir = self
                    .cursor
                    .parent()
                    .context("cursor path has no parent directory")?;
                tempfile::tempfile_in(dir)?.write_all(&[0; 128])?;
            }
        }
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
        let cursor = self
            .text("__CURSOR")
            .context("journal entry has no cursor")?;
        let time = self
            .text("__REALTIME_TIMESTAMP")
            .and_then(|time| time.parse().ok())
            .and_then(|time| Timestamp::from_microsecond(time).ok())
            .context("journal entry has no valid time")?;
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
    use tokio::sync::watch;

    use super::*;

    /// The senders of the folds of [`folds`].
    type Senders = (
        watch::Sender<Option<Record<protocol::Declaration>>>,
        watch::Sender<protocol::Deploys>,
        watch::Sender<protocol::Statuses>,
        watch::Sender<protocol::Progresses>,
    );

    /// Returns the folds of an empty log, and their senders, which keep them open.
    fn folds() -> (Senders, Folds) {
        let (declared, declarations) = watch::channel(None);
        let (deployed, deploys) = watch::channel(protocol::Deploys::default());
        let (statused, statuses) = watch::channel(protocol::Statuses::default());
        let (progressed, progresses) = watch::channel(protocol::Progresses::default());
        let folds = Folds::new(declarations, deploys, statuses, progresses);
        ((declared, deployed, statused, progressed), folds)
    }

    // An entry of the host process, as `journalctl --output=json` wrote it on a NixOS host, reads
    // as its unit, priority, time and message with the event's fields; systemd's entry about the
    // unit names the unit it is about.
    #[test]
    fn entries_read_as_diagnostics() {
        let process = r#"{"__CURSOR":"s=1;i=2","__REALTIME_TIMESTAMP":"1794994200123456","PRIORITY":"4","_SYSTEMD_UNIT":"locket.service","SYSLOG_IDENTIFIER":"locket","MESSAGE":"building","F_HOST":"fade","F_ERROR":"exit 1","TARGET":"daemon::tasks::builder","CODE_LINE":"155"}"#;
        let entry: Entry = serde_json::from_str(process).expect("an entry");
        let (cursor, diagnostic) = entry.diagnostic().expect("a diagnostic");
        assert_eq!(cursor, "s=1;i=2");
        assert_eq!(
            diagnostic,
            Diagnostic {
                unit: "locket.service".into(),
                priority: Priority::Warning,
                time: "2026-11-18T09:30:00.123456Z".parse().expect("a time"),
                message: "building error=exit 1 host=fade".into(),
            }
        );

        let systemd = r#"{"__CURSOR":"s=1;i=3","__REALTIME_TIMESTAMP":"1794994200123457","PRIORITY":"6","_SYSTEMD_UNIT":"init.scope","UNIT":"locket-switch.service","MESSAGE":[102,97,105,108,101,100]}"#;
        let entry: Entry = serde_json::from_str(systemd).expect("an entry");
        let (_, diagnostic) = entry.diagnostic().expect("a diagnostic");
        assert_eq!(diagnostic.unit, "locket-switch.service");
        assert_eq!(diagnostic.message, "failed");
    }

    /// Returns the line `journalctl --output=json` writes for the entry `index` with `message`.
    fn line(index: usize, message: &str) -> String {
        format!(
            r#"{{"__CURSOR":"s=1;i={index}","__REALTIME_TIMESTAMP":"{}","_SYSTEMD_UNIT":"locket.service","MESSAGE":"{message}"}}"#,
            1_794_994_200_000_000 + index
        ) + "\n"
    }

    /// Binds an endpoint on loopback alone, with relays disabled: the author of a log's records in
    /// process.
    async fn endpoint() -> iroh::Endpoint {
        iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[7; 32]))
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("a loopback address")
            .bind()
            .await
            .expect("an endpoint")
    }

    /// Forwards `journal` to a new log that authorizes every append, and returns each
    /// diagnostic's message and the saved cursor.
    async fn forwarded(journal: String) -> (Vec<String>, String) {
        let state = tempfile::tempdir().expect("a directory");
        let server =
            Server::open(state.path().join("log"), |_: &EndpointId, _: &str| true).expect("a log");
        let log = server.client(&endpoint().await);
        let cursor = state.path().join("cursor");
        let mut forwarder = Journal::new(["unused"], cursor.clone(), &log);
        let (_senders, mut folds) = folds();
        forwarder
            .forward(journal.as_bytes(), &mut folds)
            .await
            .expect("the journal forwarded to its end");
        let folded = log
            .fold(Vec::<Record<Diagnostic>>::push)
            .await
            .expect("the fold");
        let messages = folded
            .borrow()
            .iter()
            .map(|record| record.payload.message.clone())
            .collect();
        (messages, fs_err::read_to_string(cursor).expect("a cursor"))
    }

    // More entries than one burst holds, yielded at once, reach the log in the journal's order,
    // and the saved cursor is the last entry's.
    #[tokio::test]
    async fn entries_yielded_together_are_appended_in_order() {
        let journal: String = (0..1000)
            .map(|index| line(index, &index.to_string()))
            .collect();
        let (messages, cursor) = forwarded(journal).await;
        let expected: Vec<String> = (0..1000).map(|index| index.to_string()).collect();
        assert_eq!(messages, expected);
        assert_eq!(cursor, "s=1;i=999");
    }

    // An entry longer than the bound is skipped, and the entries around it are forwarded.
    #[tokio::test]
    async fn entry_longer_than_the_bound_is_skipped() {
        let journal = line(0, "before") + &line(1, &"x".repeat(ENTRY)) + &line(2, "after");
        let (messages, cursor) = forwarded(journal).await;
        assert_eq!(messages, ["before", "after"]);
        assert_eq!(cursor, "s=1;i=2");
    }

    // A forwarder appends only where a cursor can be saved. One that starts over a directory
    // that takes no write, as on a full disk, appends no entry until it does. A cursor that then
    // fails to save stops the forwarding after the burst the log stored: the entries the journal
    // yields meanwhile wait, and are appended once, in order, when the cursor saves. Each time
    // forwarding stops, the log holds one diagnostic that says so, appended as it is. The clock is
    // paused: the backoff and the test's waits pass at once, in the order of their deadlines.
    #[tokio::test(start_paused = true)]
    async fn forwarding_stops_while_the_cursor_fails_to_save() {
        use std::os::unix::fs::PermissionsExt as _;
        use tokio::io::AsyncWriteExt as _;

        let state = tempfile::tempdir().expect("a directory");
        let server =
            Server::open(state.path().join("log"), |_: &EndpointId, _: &str| true).expect("a log");
        // Unbounded: the paused clock passes a bound while the store's writer thread commits.
        let log = server.client(&endpoint().await).timeout(None);
        let full = state.path().join("full");
        fs_err::create_dir(&full).expect("a directory");
        let writable = |writable: bool| {
            let mode = std::fs::Permissions::from_mode(if writable { 0o755 } else { 0o555 });
            fs_err::set_permissions(&full, mode).expect("the directory's mode");
        };
        writable(false);
        let cursor = full.join("cursor");

        let mut forwarder = Journal::new(["unused"], cursor.clone(), &log);
        let (mut journal, yielded) = tokio::io::duplex(1 << 16);
        let forwarding = tokio::spawn(async move {
            let (_senders, mut folds) = folds();
            forwarder.forward(yielded, &mut folds).await
        });
        let mut folded = log
            .fold(Vec::<Record<Diagnostic>>::push)
            .await
            .expect("the fold");
        let burst = |entries: std::ops::Range<usize>| -> String {
            entries
                .map(|index| line(index, &index.to_string()))
                .collect()
        };
        // Returns each diagnostic's message once the log holds `count` or more, a stop as
        // `stopped`. A test that never gets there is ended by nextest's slow-timeout.
        let mut holds = async |count: usize| -> Vec<String> {
            let records = folded
                .wait_for(|records| records.len() >= count)
                .await
                .expect("the fold");
            let message = |record: &Record<Diagnostic>| {
                let message = &record.payload.message;
                let stopped = message.starts_with(STOPPED) && record.payload.unit == UNIT;
                if stopped {
                    "stopped".to_owned()
                } else {
                    message.clone()
                }
            };
            records.iter().map(message).collect()
        };
        // Returns once the cursor's file reads `saved`: the forwarder saves it after the log
        // answers, which may be after the fold holds the burst.
        let saved = async |saved: &str| {
            while fs_err::read_to_string(&cursor).ok().as_deref() != Some(saved) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        // Appends a diagnostic reading `waited`: the store commits in the order appends arrive,
        // so once the log holds it, it holds every append the forwarder sent before.
        let mut marks = log.writer::<Diagnostic>();
        let mut waited = async || {
            let mark = Diagnostic {
                unit: "test".to_owned(),
                priority: Priority::Informational,
                time: Timestamp::now(),
                message: "waited".to_owned(),
            };
            marks.append(&mark).await.expect("an append");
        };

        journal
            .write_all(burst(0..3).as_bytes())
            .await
            .expect("a burst");
        assert_eq!(holds(1).await, ["stopped"]);
        tokio::time::sleep(Duration::from_secs(2)).await;
        waited().await;
        assert_eq!(
            holds(2).await,
            ["stopped", "waited"],
            "no entry is appended before a cursor can save"
        );
        writable(true);
        assert_eq!(holds(5).await[2..], ["0", "1", "2"]);
        saved("s=1;i=2").await;

        writable(false);
        journal
            .write_all(burst(3..6).as_bytes())
            .await
            .expect("a burst");
        assert_eq!(holds(9).await[5..], ["3", "4", "5", "stopped"]);
        journal
            .write_all(burst(6..9).as_bytes())
            .await
            .expect("a burst");
        tokio::time::sleep(Duration::from_secs(3)).await;
        waited().await;
        assert_eq!(
            holds(10).await[9..],
            ["waited"],
            "no entry is appended past an unsaved cursor"
        );
        assert_eq!(
            fs_err::read_to_string(&cursor).expect("a cursor"),
            "s=1;i=2"
        );
        assert!(!forwarding.is_finished());

        writable(true);
        assert_eq!(holds(13).await[10..], ["6", "7", "8"]);
        drop(journal);
        let ended = forwarding.await.expect("the forwarder");
        ended.expect("the journal forwarded to its end");
        assert_eq!(fs_err::read_to_string(cursor).expect("a cursor"), "s=1;i=8");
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
        let journal = Journal::new(matches, cursor.to_owned(), log);
        let (_senders, folds) = folds();
        let forwarding = tokio::spawn(journal.run(folds));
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
        let log = server.client(&endpoint().await);
        let identifier = format!("locket-test-{}", Timestamp::now().as_nanosecond());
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
        let log = server.client(&endpoint().await);
        let identifier = format!("locket-test-{}", Timestamp::now().as_nanosecond());
        write(&identifier, &["refused"]).await;

        let matches = [format!("SYSLOG_IDENTIFIER={identifier}")];
        let journal = Journal::new(matches, state.path().join("cursor"), &log);
        let ((declared, _deployed, _statused, _progressed), folds) = folds();
        let forwarding = tokio::spawn(journal.run(folds));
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
