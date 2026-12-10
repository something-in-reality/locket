//! What the log holds, as a person reads it: `status`, what each host runs; `logs`, the lines
//! its components wrote to standard error; and `ssh`, a shell on a host.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use futures::stream::MapErr;
use futures::{StreamExt as _, TryStreamExt as _};
use identity::EndpointId;
use jiff::{SignedDuration, Timestamp};
use kernel::{Message, Pipe};
use log::Offset;
use schema::declaration::Declaration;
use schema::kernel::Diagnostic;
use schema::ssh::Open;
use schema::{Event as _, Name, native};
use tokio::io::{SimplexStream, WriteHalf};
use tokio_util::io::{ReaderStream, StreamReader};

use crate::deploy::{self, Refusal, Started, Store};
use crate::follow::{self, Observed};
use crate::{Command, Exit, render};

/// The most events one read of `locket:diagnostic@1` takes.
const PAGE: usize = 256;

/// How often `status --watch` reads the log again.
const POLL: Duration = Duration::from_secs(1);

/// The bytes the session's input holds before its writer waits.
const BUFFER: usize = 64 * 1024;

/// How `status` shows what the hosts run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shown {
    /// Adds each host's system beneath it.
    pub long: bool,
    /// Shows the hosts again as what the log holds changes, until interrupted.
    pub watch: bool,
}

/// A time `--since` or `--until` names: a timestamp, or a span before now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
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

/// Which lines `logs` prints: a host's, of one component or every component, between two times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// The host.
    pub host: Name,
    /// The component; every component where `None`.
    pub component: Option<Name>,
    /// The earliest line's time.
    pub since: Option<Moment>,
    /// The latest line's time.
    pub until: Option<Moment>,
    /// Whether to keep printing lines as the log takes them, until interrupted.
    pub follow: bool,
}

impl Query {
    /// Returns whether the line `diagnostic`, which the log took at `time`, is one the query
    /// selects, `now` being now.
    fn selects(&self, diagnostic: &Diagnostic, time: Timestamp, now: Timestamp) -> bool {
        diagnostic.host == self.host
            && self
                .component
                .as_ref()
                .is_none_or(|component| *component == diagnostic.component)
            && self.since.is_none_or(|since| time >= since.at(now))
            && self.until.is_none_or(|until| time <= until.at(now))
    }
}

/// Returns the line of `event` of `locket:diagnostic@1` where `query` selects it, `now` being
/// now: its time to the second, its component and the line.
fn line(query: &Query, event: &log::Event, now: Timestamp) -> Option<String> {
    let diagnostic = schema::decode::<Diagnostic>(event.value.as_deref()?).ok()?;
    let millisecond = i64::try_from(event.time).ok()?;
    let time = Timestamp::from_millisecond(millisecond).ok()?;
    query
        .selects(&diagnostic, time, now)
        .then(|| render::diagnostic(time, &diagnostic))
}

impl Command {
    /// Starts the operator's kernel with no component and its store in memory, and returns it
    /// with the declaration running.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Undeclared`] where no declaration is published, and the errors of
    /// [`Command::reach`] and the kernel.
    async fn published(self) -> Result<(Started, Declaration)> {
        let reach = self.reach()?;
        let started = self.start(reach, BTreeMap::new(), Store::Memory).await?;
        let running = started.running.as_ref().ok_or(Refusal::Undeclared)?;
        let declaration = running.declaration.clone();
        Ok((started, declaration))
    }

    /// Writes to `out` what each host of the declaration running runs, beside its switch; with
    /// [`Shown::watch`], again each time it changes. Exits converged where each runs it, failed
    /// where one failed, and unfinished otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Undeclared`] where no declaration is published,
    /// [`Refusal::Unreachable`] where the log does not answer, and the errors of the files, the
    /// kernel and `out`.
    pub async fn status(self, shown: Shown, out: &mut (dyn Write + Send)) -> Result<Exit> {
        let (started, declaration) = self.published().await?;
        let mut last = None;
        loop {
            let observed: Observed = follow::observe(started.kernel.log(), &declaration)
                .await
                .map_err(Refusal::Unreachable)?;
            let lines = render::status(
                &declaration,
                &observed.statuses,
                &observed.switches,
                shown.long,
            );
            if last.as_ref() != Some(&lines) {
                if last.is_some() {
                    writeln!(out)?;
                }
                for line in &lines {
                    writeln!(out, "{line}")?;
                }
                last = Some(lines);
            }
            if !shown.watch {
                let progress = follow::progress(&declaration, &observed);
                return Ok(follow::verdict(&progress).unwrap_or(Exit::Unfinished));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Writes to `out` each line the log holds that `query` selects; with [`Query::follow`],
    /// then each as the log takes it, until interrupted.
    ///
    /// # Errors
    ///
    /// As [`Command::status`].
    pub async fn logs(self, query: &Query, out: &mut (dyn Write + Send)) -> Result<Exit> {
        let (started, _) = self.published().await?;
        let log = started.kernel.log();
        let now = Timestamp::now();
        let mut from = Offset::from(0);
        loop {
            let events = log
                .range(&Diagnostic::TOPIC, from, PAGE)
                .await
                .map_err(Refusal::Unreachable)?;
            let Some(last) = events.last() else {
                break;
            };
            from = last.offset.next();
            for line in events.iter().filter_map(|event| line(query, event, now)) {
                writeln!(out, "{line}")?;
            }
        }
        if !query.follow {
            return Ok(Exit::Converged);
        }
        let mut events = std::pin::pin!(log.follow(&Diagnostic::TOPIC, from));
        while let Some(event) = events.next().await {
            let event = event.map_err(Refusal::Unreachable)?;
            if let Some(line) = line(query, &event, Timestamp::now()) {
                writeln!(out, "{line}")?;
            }
        }
        Ok(Exit::Converged)
    }

    /// Opens a stream to the sshd of the host `host`: derives the host's endpoint id from the key
    /// and the locket's name, binds an endpoint under the locket's key on its relay, and sends
    /// the host's `ssh` the request [`Open`]. Starts no kernel, and reads no log.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Command::reach`], of the endpoint, and of the request.
    pub async fn connect(self, host: &Name) -> Result<Connection> {
        let reach = self.reach()?;
        let seed = reach.seed(&self.root).child(host);
        let keys = ssh::Keys::from(&seed);
        let peer = EndpointId::from(seed.id());
        let endpoint = deploy::builder(
            &self.root,
            &reach,
            self.operator,
            self.directories,
            BTreeMap::new(),
        )
        .await?
        .into_endpoint();
        let (input, writer) = tokio::io::simplex(BUFFER);
        let input: Pipe = Box::pin(
            ReaderStream::new(input).map_err(|error| schema::Error::Retry(error.to_string())),
        );
        let message = Message {
            value: Open,
            streams: vec![input],
        };
        let ssh = Name::from_static(native::SSH);
        let response = kernel::call::<Open>(&endpoint, peer, &ssh, message)
            .await
            .map_err(|error| anyhow!(error).context(format!("failed to reach `{host}`")))?;
        let output = response
            .streams
            .into_iter()
            .next()
            .context("the session has no output")?;
        let unpiped: fn(schema::Error) -> io::Error = io::Error::other;
        let output = StreamReader::new(output.map_err(unpiped));
        Ok(Connection {
            stream: tokio::io::join(output, writer),
            keys,
            endpoint,
        })
    }

    /// Opens a shell, or runs `argv`, on the host `host` as `user`, over [`Command::connect`]'s
    /// stream, and returns its exit code.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Command::connect`] and of the session.
    pub async fn ssh(self, host: &Name, user: &str, argv: &[String]) -> Result<u8> {
        let Connection {
            stream,
            keys,
            endpoint,
        } = self.connect(host).await?;
        let session = ssh::Session::connect(stream, &keys, user).await?;
        let exit = session.attach(argv).await?;
        session.close().await?;
        endpoint.close().await;
        Ok(exit.code())
    }
}

/// A stream to a host's sshd, which `ssh` speaks SSH over: what is written is sshd's standard
/// input, and what is read its standard output.
pub type Stream = tokio::io::Join<
    StreamReader<MapErr<Pipe, fn(schema::Error) -> io::Error>, Bytes>,
    WriteHalf<SimplexStream>,
>;

/// A host's sshd reached: the stream to it, the keys of its sshd and of the operator's session,
/// which the key derives, and the endpoint the stream is carried on, open while it lives.
pub struct Connection {
    /// The stream.
    pub stream: Stream,
    keys: ssh::Keys,
    endpoint: net::Endpoint,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use schema::Principal;

    use super::*;

    // A moment is a timestamp or a positive span before now.
    #[test]
    fn a_moment_is_a_timestamp_or_a_span_before_now() {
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

    // A query selects its host's lines, of its component, between its times; each is a line of
    // its time, its component and what the component wrote.
    #[test]
    fn a_query_selects_a_host_s_lines_of_a_component_between_two_times() {
        let now: Timestamp = "2026-12-03T10:00:00Z".parse().expect("a timestamp");
        let event = |host: &str, component: &str, time: &str| {
            let diagnostic = Diagnostic {
                host: host.parse().expect("a name"),
                component: component.parse().expect("a name"),
                line: "failed to fold the log".into(),
            };
            let time: Timestamp = time.parse().expect("a time");
            log::Event {
                topic: Diagnostic::TOPIC,
                offset: Offset::from(1),
                key: String::new(),
                value: Some(schema::encode(&diagnostic)),
                author: Principal::Anonymous,
                time: u64::try_from(time.as_millisecond()).expect("after the epoch"),
            }
        };
        let query = Query {
            host: Name::from_static("exeter"),
            component: Some(Name::from_static("log")),
            since: Some(Moment::Ago(SignedDuration::from_hours(1))),
            until: None,
            follow: false,
        };
        let selected = |event: log::Event| line(&query, &event, now);
        assert!(selected(event("york", "log", "2026-12-03T09:30:00Z")).is_none());
        assert!(selected(event("exeter", "blob", "2026-12-03T09:30:00Z")).is_none());
        assert!(selected(event("exeter", "log", "2026-12-03T08:30:00Z")).is_none());
        let shown = selected(event("exeter", "log", "2026-12-03T09:30:00.5Z"));
        expect![[r#"Some("2026-12-03T09:30:00Z log: failed to fold the log")"#]]
            .assert_eq(&format!("{shown:?}"));
    }
}
