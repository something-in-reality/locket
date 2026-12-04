//! [`forward`]: the host forwards the journal entries of locket's units to the `diagnostic`
//! topic, the one way they reach the locket.
//!
//! It follows the journal through libsystemd's sd-journal after the cursor it saved, as Vector's
//! journald source follows it with `journalctl`, on a thread of its own ([`Read`]), appends a
//! `Diagnostic` for each entry, the entries the journal has yielded together in one burst, and
//! saves the cursor of the last entry stored once the log answers, so a restarted daemon resumes
//! after the last entry the log holds. An append the log refuses, as it refuses every host the
//! newest `Declaration` does not name, waits for the log's folds to change, as a new
//! `Declaration` changes them, and is sent again with the entries after it, so the journal waits
//! in its place. An append the log fails to answer within its bound is sent again at once, and
//! logs nothing: the folds log that the log is away, and an entry for each attempt would be
//! forwarded in turn.
//!
//! The forwarder appends only where a cursor can be saved, as `systemd-journal-upload` checks its
//! state file before it uploads and ends when a save fails: it writes beside the cursor's file
//! before its first append, and a cursor that fails to save, as on a full disk, stops the
//! forwarding, which logs that once and writes again on a backoff. The next burst is appended
//! once the cursor of the one before is saved, so an entry is appended once however long the disk
//! stays full and however often the daemon restarts meanwhile. The line that says forwarding has
//! stopped is also appended as a `Diagnostic` of its own, which needs no cursor, so the locket
//! reads why this host's journal has gone quiet.
//!
//! An entry longer than [`ENTRY`] is skipped and logged in its place. Forwarding logs nothing
//! else per entry, and neither does the log's server per append, so the topic holds what locket
//! logs and nothing it causes itself.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use control::{Diagnostic, Folds, Priority};
use futures_util::{Stream, StreamExt as _};
use identity::file;
use jiff::Timestamp;
use log::{Batch, Writer};
use net::Backoff;
use systemd::journal::{self, JournalRef};
use tokio::sync::mpsc;
use tracing::{info, warn};

use super::UNIT;
use crate::supervisor::changed;

/// The longest entry the forwarder appends, its fields' bytes together: above the 48 KiB
/// journald's `LineMax=` gives a line of a unit's output, with the entry's other fields, and
/// below the 16 MiB one message of the log's protocol carries.
const ENTRY: usize = 1 << 20;

/// The most entries one burst appends: the most the log's store commits as one group.
const BATCH: usize = 256;

/// The longest the journal's reader waits for a new entry before it checks that the forwarder
/// still reads it.
const WAIT: Duration = Duration::from_secs(1);

/// The waits before each further write of a cursor that failed to save: from 1 s, doubling up to
/// a minute, without end.
const SAVE: Backoff = Backoff::new(Duration::from_secs(1), Duration::from_mins(1));

/// What the forwarder says when a cursor fails to save.
const STOPPED: &str = "journal forwarding stopped";

/// Journal matches that hold together, each a field and its value; the entries of a forwarder are
/// those any of its conjunctions selects.
pub(crate) type Conjunction = Vec<(String, String)>;

/// Returns the conjunctions that select the entries of the system unit `unit`, as
/// `journalctl --unit` selects them: its own, its core dumps, systemd's about it, and those an
/// authorized daemon writes about it.
pub(crate) fn unit(unit: &str) -> [Conjunction; 4] {
    let matches = |matches: &[(&str, &str)]| -> Conjunction {
        (matches.iter())
            .map(|(field, value)| ((*field).to_owned(), (*value).to_owned()))
            .collect()
    };
    [
        matches(&[("_SYSTEMD_UNIT", unit)]),
        matches(&[
            ("MESSAGE_ID", "fc2e22bc6ee647b6b90729ab34a250b1"),
            ("_UID", "0"),
            ("COREDUMP_UNIT", unit),
        ]),
        matches(&[("_PID", "1"), ("UNIT", unit)]),
        matches(&[("_UID", "0"), ("OBJECT_SYSTEMD_UNIT", unit)]),
    ]
}

/// Follows the journal entries any of `matches` selects from after the cursor saved at `cursor`,
/// or from the journal's first, and appends them with `writer` ([`forward_from`]), waiting on
/// `folds` while the log refuses.
///
/// # Errors
///
/// Always once it ends: the cursor's file failing to read, the journal failing to open, read or
/// end, an append failing other than by a refusal or the log's bound, and the folds ending.
pub(crate) async fn forward(
    matches: Vec<Conjunction>,
    cursor: &Path,
    writer: &Writer,
    folds: &mut Folds,
) -> Result<()> {
    let read = Read::resuming(matches, cursor)?;
    forward_from(read.spawn()?, cursor, writer, folds).await?;
    bail!("journal reader ended")
}

/// Appends the entries `journal` yields until it ends, once the cursor's directory takes a
/// write: the entries it has yielded together go to the log together, and the cursor of the last
/// one stored is saved at `cursor` once the log answers, before the next burst is appended
/// ([`save`]). An append the log refuses waits for the next change of `folds`, and it and the
/// entries after it are sent again; so is an append the log fails to answer, at once. An entry
/// longer than [`ENTRY`] is skipped, and logged in its place.
async fn forward_from(
    journal: impl Stream<Item = Result<Entry>> + Unpin,
    cursor: &Path,
    writer: &Writer,
    folds: &mut Folds,
) -> Result<()> {
    save(cursor, None, writer).await;
    let mut yielded = journal.ready_chunks(BATCH);
    while let Some(read) = yielded.next().await {
        let mut entries = Vec::with_capacity(read.len());
        for entry in read {
            let entry = entry?;
            if entry.length > ENTRY {
                warn!(
                    length = entry.length,
                    bound = ENTRY,
                    "skipped journal entry over bound"
                );
                continue;
            }
            entries.push(entry.diagnostic()?);
        }
        let Some((last, _)) = entries.last() else {
            continue;
        };
        let mut batch = Batch::new();
        for (_, diagnostic) in &entries {
            batch.put(diagnostic);
        }
        loop {
            match writer.commit(&batch).await {
                Ok(_) => break,
                Err(error) if error.is_timeout() => {}
                Err(error) if error.is_refused() => changed(folds).await?,
                Err(error) => return Err(error.into()),
            }
        }
        save(cursor, Some(last), writer).await;
    }
    Ok(())
}

/// Saves `saved` at `cursor`, or with none writes what a save would beside the cursor's file, and
/// returns once that is written. While the write fails, as on a full disk, writes again on
/// [`SAVE`]'s waits, and says once that forwarding has stopped, in the journal and in a
/// `Diagnostic` appended with `writer` as it is, and once in the journal that it resumes.
async fn save(cursor: &Path, saved: Option<&str>, writer: &Writer) {
    let mut waits = SAVE;
    let mut stopped = false;
    while let Err(error) = write(cursor, saved) {
        if !stopped {
            let error = format!("{error:#}");
            warn!(error, "{STOPPED}");
            let said = Diagnostic {
                unit: UNIT.to_owned(),
                priority: Priority::Warning,
                time: Timestamp::now(),
                message: format!("{STOPPED} error={error}"),
            };
            // The stop is said best-effort: the journal says it too.
            writer.commit(Batch::new().put(&said)).await.ok();
            stopped = true;
        }
        tokio::time::sleep(waits.next()).await;
    }
    if stopped {
        info!("journal forwarding resumed");
    }
}

/// Writes `saved` as the file `cursor`, whole, or with none as many bytes as one holds to an
/// unnamed file in its directory.
fn write(cursor: &Path, saved: Option<&str>) -> Result<()> {
    match saved {
        Some(saved) => {
            file::write(cursor, 0o600, |file| file.write_all(saved.as_bytes()))?;
        }
        None => {
            let dir = cursor
                .parent()
                .context("cursor path has no parent directory")?;
            tempfile::tempfile_in(dir)?.write_all(&[0; 128])?;
        }
    }
    Ok(())
}

/// One entry of the journal: its cursor, its time in microseconds since the epoch, each field
/// by name, a repeated field's last value, as text decoded lossily, and the bytes of its fields
/// together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    cursor: String,
    time: i64,
    fields: BTreeMap<String, String>,
    length: usize,
}

impl Entry {
    /// Returns the entry `journal` is at.
    fn read(journal: &mut JournalRef) -> Result<Entry> {
        let cursor = journal
            .cursor()
            .context("failed to read a journal cursor")?;
        let time = journal
            .timestamp_usec()
            .context("failed to read a journal entry's time")?;
        let mut fields = BTreeMap::new();
        let mut length = 0;
        journal.restart_data();
        while let Some(field) = journal
            .enumerate_data()
            .context("failed to read a journal entry's fields")?
        {
            length += field.data().len();
            let value = field.value().unwrap_or_default();
            fields.insert(
                String::from_utf8_lossy(field.name()).into_owned(),
                String::from_utf8_lossy(value).into_owned(),
            );
        }
        Ok(Entry {
            cursor,
            time: i64::try_from(time).context("journal entry has no valid time")?,
            fields,
            length,
        })
    }

    /// Returns the field `name`.
    fn text(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }

    /// Returns the entry's cursor and its `Diagnostic`: the unit it is of, `UNIT` for systemd's
    /// own entries about the unit and `_SYSTEMD_UNIT` otherwise; its priority, informational when
    /// it states none; its time; and its message, followed by each field of the event as
    /// `tracing-journald` writes them, `F_<NAME>`, as ` <name>=<value>` in the order of the names.
    fn diagnostic(&self) -> Result<(String, Diagnostic)> {
        let time =
            Timestamp::from_microsecond(self.time).context("journal entry has no valid time")?;
        let priority = self
            .text("PRIORITY")
            .and_then(|priority| priority.parse().ok())
            .and_then(Priority::from_repr)
            .unwrap_or(Priority::Informational);
        let unit = self
            .text("UNIT")
            .or_else(|| self.text("_SYSTEMD_UNIT"))
            .unwrap_or_default()
            .to_owned();
        let mut message = self.text("MESSAGE").unwrap_or_default().to_owned();
        for (name, value) in &self.fields {
            if let Some(field) = name.strip_prefix("F_") {
                message.push_str(&format!(" {}={value}", field.to_lowercase()));
            }
        }
        let diagnostic = Diagnostic {
            unit,
            priority,
            time,
            message,
        };
        Ok((self.cursor.clone(), diagnostic))
    }
}

/// A read of the system journal: the entries any of `matches` selects, every entry where it is
/// empty, from after the entry at the cursor `after`, or from the journal's first, waiting at the
/// journal's end for new ones, as `journalctl --follow --after-cursor` reads.
#[derive(Debug, Clone)]
pub(crate) struct Read {
    pub(crate) matches: Vec<Conjunction>,
    pub(crate) after: Option<String>,
}

impl Read {
    /// Returns the read of `matches` from after the entry whose cursor is saved at `cursor`, or
    /// from the journal's first while none is.
    ///
    /// # Errors
    ///
    /// The cursor's file failing to read.
    fn resuming(matches: Vec<Conjunction>, cursor: &Path) -> Result<Read> {
        let after = file::optional(fs_err::read_to_string(cursor))?;
        let after = after.map(|cursor| cursor.trim().to_owned());
        Ok(Read { matches, after })
    }

    /// Returns the entries the read yields, read on a thread of its own, which ends once the
    /// stream is dropped, within [`WAIT`] while it waits; a failure to read is the last item.
    ///
    /// # Errors
    ///
    /// The thread failing to start.
    pub(crate) fn spawn(self) -> Result<impl Stream<Item = Result<Entry>> + Unpin + use<>> {
        let (sender, mut receiver) = mpsc::channel(BATCH);
        std::thread::Builder::new()
            .name(String::from("journal"))
            .spawn(move || {
                if let Err(error) = self.read(&sender) {
                    sender.blocking_send(Err(error)).ok();
                }
            })
            .context("failed to start the journal's reader")?;
        Ok(futures_util::stream::poll_fn(move |cx| {
            receiver.poll_recv(cx)
        }))
    }

    /// Sends each entry of the read to `entries`, every field whole, however long. Returns once
    /// the read ends, or once `entries` is closed.
    ///
    /// # Errors
    ///
    /// The journal failing to open, to take a match, to seek or to read.
    fn read(&self, entries: &mpsc::Sender<Result<Entry>>) -> Result<()> {
        let mut journal = journal::OpenOptions::default()
            .system(true)
            .local_only(true)
            .open()
            .context("failed to open the journal")?;
        journal
            .set_data_threshold(0)
            .context("failed to read the journal's fields whole")?;
        for (index, conjunction) in self.matches.iter().enumerate() {
            if index > 0 {
                journal.match_or().context("failed to match the journal")?;
            }
            for (field, value) in conjunction {
                journal
                    .match_add(field, value.as_str())
                    .context("failed to match the journal")?;
            }
        }
        // An entry the reader is at that is not yet sent: the first after the cursor's, where the
        // journal no longer holds the cursor's own.
        let mut at = false;
        if let Some(cursor) = &self.after {
            journal
                .seek_cursor(cursor)
                .with_context(|| format!("failed to seek the journal to cursor `{cursor}`"))?;
            at = journal.next().context("failed to read the journal")? > 0
                && !journal
                    .test_cursor(cursor)
                    .context("failed to read the journal")?;
        }
        loop {
            if !at && journal.next().context("failed to read the journal")? == 0 {
                journal
                    .wait(Some(WAIT))
                    .context("failed to wait on the journal")?;
                if entries.is_closed() {
                    return Ok(());
                }
                continue;
            }
            at = false;
            if entries.blocking_send(Entry::read(&mut journal)).is_err() {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use control::Folds;
    use log::Record;

    use super::*;
    use crate::testing::{endpoint, led};

    /// Returns the entry at `cursor` of `time`, in microseconds since the epoch, holding `fields`.
    fn entry(cursor: &str, time: i64, fields: &[(&str, &str)]) -> Entry {
        let fields: BTreeMap<String, String> = fields
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        Entry {
            cursor: cursor.to_owned(),
            time,
            length: fields
                .iter()
                .map(|(name, value)| name.len() + 1 + value.len())
                .sum(),
            fields,
        }
    }

    // An entry of the host process, as journald holds one on a NixOS host, reads as its unit,
    // priority, time and message with the event's fields; systemd's entry about the unit names
    // the unit it is about.
    #[test]
    fn entries_read_as_diagnostics() {
        let process = entry(
            "s=1;i=2",
            1_794_994_200_123_456,
            &[
                ("PRIORITY", "4"),
                ("_SYSTEMD_UNIT", "locket.service"),
                ("SYSLOG_IDENTIFIER", "locket"),
                ("MESSAGE", "building"),
                ("F_HOST", "fade"),
                ("F_ERROR", "exit 1"),
                ("TARGET", "daemon::tasks::builder"),
                ("CODE_LINE", "155"),
            ],
        );
        let (cursor, diagnostic) = process.diagnostic().expect("a diagnostic");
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

        let systemd = entry(
            "s=1;i=3",
            1_794_994_200_123_457,
            &[
                ("PRIORITY", "6"),
                ("_SYSTEMD_UNIT", "init.scope"),
                ("UNIT", "locket-switch.service"),
                ("MESSAGE", "failed"),
            ],
        );
        let (_, diagnostic) = systemd.diagnostic().expect("a diagnostic");
        assert_eq!(diagnostic.unit, "locket-switch.service");
        assert_eq!(diagnostic.priority, Priority::Informational);
        assert_eq!(diagnostic.message, "failed");
    }

    // A unit's entries are its own, its core dumps', and those systemd and authorized daemons
    // write about it, as `journalctl --unit` selects them.
    #[test]
    fn a_units_entries_are_those_journalctl_selects() {
        let selected: Vec<Vec<String>> = unit("locket.service")
            .iter()
            .map(|conjunction| {
                conjunction
                    .iter()
                    .map(|(field, value)| format!("{field}={value}"))
                    .collect()
            })
            .collect();
        assert_eq!(
            selected,
            [
                vec!["_SYSTEMD_UNIT=locket.service"],
                vec![
                    "MESSAGE_ID=fc2e22bc6ee647b6b90729ab34a250b1",
                    "_UID=0",
                    "COREDUMP_UNIT=locket.service"
                ],
                vec!["_PID=1", "UNIT=locket.service"],
                vec!["_UID=0", "OBJECT_SYSTEMD_UNIT=locket.service"],
            ]
        );
    }

    /// Returns the entry `index` of `locket.service` with `message`.
    fn line(index: usize, message: &str) -> Entry {
        let time = 1_794_994_200_000_000 + i64::try_from(index).expect("a small index");
        entry(
            &format!("s=1;i={index}"),
            time,
            &[("_SYSTEMD_UNIT", "locket.service"), ("MESSAGE", message)],
        )
    }

    /// Returns a journal that yields `entries` at once, then ends.
    fn yielding(entries: Vec<Entry>) -> impl Stream<Item = Result<Entry>> + Unpin {
        futures_util::stream::iter(entries.into_iter().map(Ok))
    }

    /// Forwards `journal` to a new log that authorizes every append, and returns each
    /// diagnostic's message and the saved cursor.
    async fn forwarded(journal: Vec<Entry>) -> (Vec<String>, String) {
        let state = tempfile::tempdir().expect("a directory");
        let endpoint = endpoint(7).await;
        let log = led(&state.path().join("log"), &endpoint)
            .await
            .client(&endpoint);
        let cursor = state.path().join("cursor");
        let mut folds = Folds::of(
            None,
            Default::default(),
            Default::default(),
            Default::default(),
        );
        let writer = log.writer();
        let forwarded = forward_from(yielding(journal), &cursor, &writer, &mut folds);
        forwarded.await.expect("the journal forwarded to its end");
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
        let journal: Vec<Entry> = (0..1000)
            .map(|index| line(index, &index.to_string()))
            .collect();
        let (messages, cursor) = forwarded(journal).await;
        let expected: Vec<String> = (0..1000).map(|index| index.to_string()).collect();
        assert_eq!(messages, expected);
        assert_eq!(cursor, "s=1;i=999");
    }

    // A forwarder started again reads from after the last entry the one before saved, and from
    // the journal's first where none saved one.
    #[tokio::test]
    async fn forwarder_resumes_from_its_cursor() {
        let state = tempfile::tempdir().expect("a directory");
        let cursor = state.path().join("cursor");
        let first = Read::resuming(Vec::new(), &cursor).expect("the read");
        assert_eq!(first.after, None);
        let endpoint = endpoint(7).await;
        let server = led(&state.path().join("log"), &endpoint).await;
        let writer = server.client(&endpoint).writer();
        let mut folds = Folds::of(
            None,
            Default::default(),
            Default::default(),
            Default::default(),
        );
        let journal = yielding(vec![line(0, "one"), line(1, "two")]);
        let forwarding = forward_from(journal, &cursor, &writer, &mut folds);
        forwarding.await.expect("the journal forwarded to its end");
        let again = Read::resuming(Vec::new(), &cursor).expect("the read");
        assert_eq!(again.after.as_deref(), Some("s=1;i=1"));
    }

    // An entry longer than the bound is skipped, and the entries around it are forwarded.
    #[tokio::test]
    async fn entry_longer_than_the_bound_is_skipped() {
        let journal = vec![
            line(0, "before"),
            line(1, &"x".repeat(ENTRY)),
            line(2, "after"),
        ];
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

        let state = tempfile::tempdir().expect("a directory");
        let endpoint = endpoint(7).await;
        let server = led(&state.path().join("log"), &endpoint).await;
        // Unbounded: the paused clock passes a bound while the store's writer thread commits.
        let log = server.client(&endpoint).timeout(None);
        let full = state.path().join("full");
        fs_err::create_dir(&full).expect("a directory");
        let writable = |writable: bool| {
            let mode = std::fs::Permissions::from_mode(if writable { 0o755 } else { 0o555 });
            fs_err::set_permissions(&full, mode).expect("the directory's mode");
        };
        writable(false);
        let cursor = full.join("cursor");

        let (journal, mut yielded) = mpsc::unbounded_channel();
        let (writer, saved_at) = (log.writer(), cursor.clone());
        let forwarding = tokio::spawn(async move {
            let mut folds = Folds::of(
                None,
                Default::default(),
                Default::default(),
                Default::default(),
            );
            let yielded = futures_util::stream::poll_fn(move |cx| yielded.poll_recv(cx));
            forward_from(yielded, &saved_at, &writer, &mut folds).await
        });
        let mut folded = log
            .fold(Vec::<Record<Diagnostic>>::push)
            .await
            .expect("the fold");
        // Yields the entries `entries` together.
        let burst = move |entries: std::ops::Range<usize>| {
            for index in entries {
                journal
                    .send(Ok(line(index, &index.to_string())))
                    .expect("a burst");
            }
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
        let marks = log.writer();
        let waited = async || {
            let mark = Diagnostic {
                unit: "test".to_owned(),
                priority: Priority::Informational,
                time: Timestamp::now(),
                message: "waited".to_owned(),
            };
            marks
                .commit(Batch::new().put(&mark))
                .await
                .expect("an append");
        };

        burst(0..3);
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
        burst(3..6);
        assert_eq!(holds(9).await[5..], ["3", "4", "5", "stopped"]);
        burst(6..9);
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
        drop(burst);
        let ended = forwarding.await.expect("the forwarder");
        ended.expect("the journal forwarded to its end");
        assert_eq!(fs_err::read_to_string(cursor).expect("a cursor"), "s=1;i=8");
    }
}
