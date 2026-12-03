//! `locket logs [LOCKET/]HOST [UNIT]`: a host's journal, read without a shell on it. The host's
//! process answers the query from journald ([`protocol::journal`]); nothing is stored on the way.
//! Each entry is a line: its time, its unit, its priority and its message.

use std::io::{self, Write as _};
use std::str::FromStr;

use anyhow::{Context as _, Result, anyhow};
use identity::EndpointId;
use jiff::{SignedDuration, Timestamp};
use protocol::journal::{self, Protocol, Query};

use crate::reach::Reach;
use crate::settings::{HostRef, Settings};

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

/// Prints the entries of `host`'s journal, of its unit `unit` or of every unit, from `since` to
/// `until`, oldest first; with `follow`, then each new entry as the journal receives it, until
/// interrupted.
///
/// # Errors
///
/// The host failing to answer, its journal failing to read, and standard output failing.
pub(crate) async fn run(
    settings: &Settings,
    host: &HostRef,
    unit: Option<String>,
    since: Option<Moment>,
    until: Option<Moment>,
    follow: bool,
) -> Result<()> {
    let (reach, id) = Reach::admitting(settings, host).await?;
    reach
        .close_after(async {
            let client = irpc::Client::<Protocol>::iroh(
                reach.endpoint().clone(),
                EndpointId::from(id),
                journal::ALPN,
            );
            let now = Timestamp::now();
            let query = Query {
                unit,
                since: since.map(|since| since.at(now)),
                until: until.map(|until| until.at(now)),
                follow,
            };
            let failed = || format!("failed to read the journal of `{host}`");
            let entries = client.server_streaming(query, 64).await;
            let mut entries = entries.with_context(failed)?;
            let mut stdout = io::stdout().lock();
            while let Some(entry) = entries.recv().await.with_context(failed)? {
                let entry = entry.map_err(|cause| anyhow!(cause)).with_context(failed)?;
                writeln!(stdout, "{:.0} {entry}", entry.time).map_err(crate::output)?;
            }
            Ok(())
        })
        .await
}

#[cfg(test)]
mod tests {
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
}
