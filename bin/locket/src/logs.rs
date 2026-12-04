//! `locket logs [LOCKET/]HOST [UNIT]`: a host's journal entries of locket's units, as the host
//! forwards them to the log's `diagnostic` topic; no protocol queries a journal. Each entry is a
//! line: its time, its unit, its priority and its message.

use std::io::{self, Write as _};
use std::str::FromStr;

use anyhow::{Context as _, Result, anyhow};
use control::Diagnostic;
use identity::EndpointId;
use jiff::{SignedDuration, Timestamp};
use log::Record;

use crate::settings::{self, HostRef, Settings};

/// A time `--since` or `--until` names: a timestamp, or a span before now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Moment {
    /// A timestamp, as RFC 3339 writes it.
    At(Timestamp),
    /// A span before now, as `1h` or `30m`.
    Ago(SignedDuration),
}

impl Moment {
    /// Returns the time the moment names, `now` being now.
    fn at(self, now: Timestamp) -> Timestamp {
        match self {
            Moment::At(time) => time,
            Moment::Ago(span) => now.saturating_sub(span).unwrap_or(Timestamp::MIN),
        }
    }
}

impl FromStr for Moment {
    type Err = anyhow::Error;

    /// Parses an RFC 3339 timestamp, or a span before now in hours, minutes and seconds.
    fn from_str(text: &str) -> Result<Moment> {
        if let Ok(time) = text.parse() {
            return Ok(Moment::At(time));
        }
        match text.parse::<SignedDuration>() {
            Ok(span) if span.is_positive() => Ok(Moment::Ago(span)),
            _ => Err(anyhow!(
                "invalid time `{text}`: neither an RFC 3339 timestamp nor a span such as `1h`"
            )),
        }
    }
}

/// Which entries `logs` prints: a host's, of one unit or every unit, between two times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    /// The unit, as `journalctl --unit` names it; every unit when `None`.
    pub(crate) unit: Option<String>,
    /// The earliest entry's time.
    pub(crate) since: Option<Moment>,
    /// The latest entry's time.
    pub(crate) until: Option<Moment>,
    /// Whether to keep printing entries as the log takes them, until interrupted.
    pub(crate) follow: bool,
}

impl Query {
    /// Returns whether the entry `diagnostic`, of the host `author`, is one of `host`'s the query
    /// selects, `now` being now.
    fn selects(&self, host: EndpointId, record: &Record<Diagnostic>, now: Timestamp) -> bool {
        let diagnostic = &record.payload;
        record.author == host
            && self
                .unit
                .as_ref()
                .is_none_or(|unit| *unit == diagnostic.unit)
            && self
                .since
                .is_none_or(|since| diagnostic.time >= since.at(now))
            && self
                .until
                .is_none_or(|until| diagnostic.time <= until.at(now))
    }
}

/// Returns the line of `diagnostic`: its time to the second, its unit, its priority and its
/// message.
fn line(diagnostic: &Diagnostic) -> String {
    format!(
        "{:.0} {} {} {}",
        diagnostic.time, diagnostic.unit, diagnostic.priority, diagnostic.message
    )
}

/// Prints the entries of `host` `query` selects, oldest first; with [`Query::follow`], then each
/// new entry as the log takes it, until interrupted.
///
/// # Errors
///
/// The key or the locket failing to read, the log failing to answer, and standard output
/// failing.
pub(crate) async fn run(settings: &Settings, host: &HostRef, query: Query) -> Result<()> {
    let root = settings::root()?;
    let membership = settings.source(host.locket.as_ref())?.membership(&root)?;
    let id = EndpointId::from(root.child(membership.name()).child(&host.host).id());
    let reach = settings::reach(&membership, &root).await?;
    reach
        .close_after(async {
            let folded = reach.log().fold(Vec::<Record<Diagnostic>>::push).await;
            let mut entries = folded.context("failed to read the log")?;
            let mut printed = 0;
            let now = Timestamp::now();
            loop {
                let lines: Vec<String> = {
                    let entries = entries.borrow_and_update();
                    let new = entries.get(printed..).unwrap_or_default();
                    printed = entries.len();
                    let selected = new.iter().filter(|record| query.selects(id, record, now));
                    selected.map(|record| line(&record.payload)).collect()
                };
                let mut stdout = io::stdout().lock();
                for line in lines {
                    writeln!(stdout, "{line}").map_err(deploy::render::output)?;
                }
                drop(stdout);
                if !query.follow {
                    return Ok(());
                }
                tokio::select! {
                    changed = entries.changed() => {
                        changed.map_err(|_| anyhow!("log connection closed"))?;
                    }
                    interrupted = tokio::signal::ctrl_c() => {
                        return interrupted.context("failed to listen for an interrupt");
                    }
                }
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use control::Priority;
    use expect_test::expect;
    use log::Offset;

    use super::*;

    // A moment is a timestamp or a positive span before now.
    #[test]
    fn moment_is_a_timestamp_or_a_span_before_now() {
        let now: Timestamp = "2026-12-03T10:00:00Z".parse().expect("a timestamp");
        let at = |text: &str| text.parse::<Moment>().expect(text).at(now);
        assert_eq!(
            at("2026-12-03T09:00:00Z"),
            now - SignedDuration::from_hours(1)
        );
        assert_eq!(at("1h"), now - SignedDuration::from_hours(1));
        assert_eq!(at("1h 30m"), now - SignedDuration::from_mins(90));
        for refused in ["", "-1h", "0s", "yesterday"] {
            assert!(refused.parse::<Moment>().is_err(), "{refused}");
        }
    }

    // The query selects the host's own entries, of its unit, between its times; each is a line
    // of its time, unit, priority and message.
    #[test]
    fn a_query_selects_a_hosts_entries_of_a_unit_between_two_times() {
        let now: Timestamp = "2026-12-03T10:00:00Z".parse().expect("a timestamp");
        let root = identity::Seed::<identity::Root>::generate();
        let locket = root.child(&"test".parse().expect("a name"));
        let id = |host: &str| EndpointId::from(locket.child(&host.parse().expect("a name")).id());
        let (host, other) = (id("a"), id("b"));
        let entry = |author: EndpointId, unit: &str, time: &str| Record {
            offset: Offset::from(1),
            time: now,
            author,
            payload: Diagnostic {
                unit: unit.to_owned(),
                priority: Priority::Error,
                time: time.parse().expect("a time"),
                message: String::from("failed to fold the log"),
            },
        };
        let query = Query {
            unit: Some(String::from("locket.service")),
            since: Some(Moment::Ago(SignedDuration::from_hours(1))),
            until: None,
            follow: false,
        };
        let selected = |record| query.selects(host, &record, now);
        assert!(selected(entry(
            host,
            "locket.service",
            "2026-12-03T09:30:00Z"
        )));
        assert!(!selected(entry(
            other,
            "locket.service",
            "2026-12-03T09:30:00Z"
        )));
        assert!(!selected(entry(
            host,
            "sshd.service",
            "2026-12-03T09:30:00Z"
        )));
        assert!(!selected(entry(
            host,
            "locket.service",
            "2026-12-03T08:30:00Z"
        )));
        let shown = line(&entry(host, "locket.service", "2026-12-03T09:30:00.5Z").payload);
        expect!["2026-12-03T09:30:00Z locket.service err failed to fold the log"].assert_eq(&shown);
    }
}
