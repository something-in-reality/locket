//! What the hosts do, as they tell it in events: [`Events`] reads each of locket's own topics as one
//! sequence, and [`Story`] folds them to the lines that a person reads. `diff`, `deploy` and `log` all
//! tell a change with these.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use futures::future::{FutureExt as _, select_all};
use schema::certificate::Certificate;
use schema::database::{Pages, Position, Record, Start};
use schema::declaration::Envelope;
use schema::kernel::{State, Status};
use schema::nix::{BUILDER, SYSTEM};
use schema::service::Failure;
use schema::thing::{self, Change, Stage, Thing};
use schema::{Event as _, Name, TopicName};
use serde_json::Value;

use crate::line::Line;
use crate::locketd::Locketd;

/// One event of a topic of locket's own.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Event {
    /// Its place among all events.
    pub(crate) position: Position,
    /// The database's time when it was written, in milliseconds since the Unix epoch.
    pub(crate) time: u64,
    /// The event that it results from, where its writer names one.
    pub(crate) cause: Option<Position>,
    /// The host whose component wrote it.
    pub(crate) host: Option<Name>,
    /// What it says.
    pub(crate) says: Says,
}

/// What an event says.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Says {
    /// A declaration was signed.
    Declared(Envelope),
    /// What a host's kernel runs.
    Runs(Status),
    /// What a controller does about a thing.
    Makes(Thing),
    /// A thing is gone.
    Gone(thing::Key),
    /// A certificate was issued.
    Certified(Certificate),
    /// A unit of a host's system failed, or runs again.
    Failed(Failure),
}

impl Event {
    /// Returns the event `record` of `topic`, or `None` for one whose value this version does not
    /// read, and for the removal of a key that says nothing.
    fn read(topic: &TopicName, record: Record) -> Option<Event> {
        let says = match (&record.value, &record.key) {
            (Some(value), _) if *topic == Envelope::TOPIC => Says::Declared(read(value)?),
            (Some(value), _) if *topic == Status::TOPIC => Says::Runs(read(value)?),
            (Some(value), _) if *topic == Thing::TOPIC => Says::Makes(read(value)?),
            (Some(value), _) if *topic == Certificate::TOPIC => Says::Certified(read(value)?),
            (Some(value), _) if *topic == Failure::TOPIC => Says::Failed(read(value)?),
            (None, Some(key)) if *topic == Thing::TOPIC => Says::Gone(key.parse().ok()?),
            _ => return None,
        };
        Some(Event {
            position: record.position,
            time: record.time,
            cause: record.cause,
            host: record.by.host().cloned(),
            says,
        })
    }

    /// Returns whether the event is about `host`: it happened there, or concerns every host.
    pub(crate) fn concerns(&self, host: &Name) -> bool {
        let there = self.host.as_ref() == Some(host);
        match &self.says {
            Says::Declared(_) => true,
            Says::Makes(Thing { key, .. }) | Says::Gone(key) => {
                let place = key.thing.as_ref().map(|at| at.place.as_str());
                there || place == Some(host.as_str())
            }
            Says::Runs(_) | Says::Certified(_) | Says::Failed(_) => there,
        }
    }
}

/// Returns the event encoded as `value`, or `None` if this version does not read it.
fn read<T: serde::de::DeserializeOwned>(value: &[u8]) -> Option<T> {
    schema::decode(value).ok()
}

/// The events of locket's own topics, read from this machine's `locketd`.
pub(crate) struct Events(Vec<(TopicName, Pages<Locketd>)>);

impl Events {
    /// Returns the events of `topics` from `start`.
    pub(crate) fn new(locketd: &Locketd, topics: &[TopicName], start: Start) -> Events {
        let pages = |topic: &TopicName| Pages::new(locketd.clone(), topic.clone(), None, start);
        let topics = topics.iter().map(|topic| (topic.clone(), pages(topic)));
        Events(topics.collect())
    }

    /// Returns the events that the topics hold, oldest first.
    ///
    /// # Errors
    ///
    /// Returns the database's error if it refuses a topic.
    pub(crate) async fn held(&mut self) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        for (topic, pages) in &mut self.0 {
            let held = pages.held().await?.into_iter();
            events.extend(held.filter_map(|record| Event::read(topic, record)));
        }
        events.sort_by_key(|event| event.position);
        Ok(events)
    }

    /// Returns the next events, once there are any. Cancel safe.
    ///
    /// # Errors
    ///
    /// Returns the database's error if it refuses a topic.
    pub(crate) async fn next(&mut self) -> Result<Vec<Event>> {
        loop {
            let next = self
                .0
                .iter_mut()
                .map(|(topic, pages)| async move { (&*topic, pages.next().await) }.boxed());
            let ((topic, page), _, _) = select_all(next).await;
            let events = page?.events.into_iter();
            let events: Vec<Event> = events
                .filter_map(|record| Event::read(topic, record))
                .collect();
            if !events.is_empty() {
                return Ok(events);
            }
        }
    }
}

/// What the events so far say, against which the next is told.
#[derive(Debug, Default)]
pub(crate) struct Story {
    /// The newest status of each host.
    pub(crate) statuses: BTreeMap<Name, Status>,
    /// The newest event of each controller, and of each thing that one makes.
    pub(crate) things: BTreeMap<thing::Key, Thing>,
}

/// A line that an event tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Told {
    /// The line.
    pub(crate) line: Line,
    /// Whether it says only that what another line told the beginning of is over.
    pub(crate) over: bool,
}

impl From<Line> for Told {
    fn from(line: Line) -> Told {
        Told { line, over: false }
    }
}

/// Returns the line that says that what another told the beginning of is over.
fn over(verb: &'static str, text: String) -> Told {
    let line = Line::status(verb, text);
    Told { line, over: true }
}

impl Story {
    /// Folds in `event`, and returns what it tells: nothing where it only says again what is known.
    pub(crate) fn tell(&mut self, event: &Event) -> Vec<Told> {
        match &event.says {
            Says::Declared(envelope) => {
                let by = envelope.signer.as_ref();
                let by = by.map_or("the locket's key".to_owned(), ToString::to_string);
                vec![Line::status("Deploying", format!("{} by {by}", envelope.serial)).into()]
            }
            Says::Runs(status) => {
                let before = self.statuses.insert(status.host.clone(), status.clone());
                runs(before.as_ref(), status)
            }
            Says::Makes(thing) => {
                let before = self.things.insert(thing.key.clone(), thing.clone());
                makes(before.as_ref(), thing).into_iter().collect()
            }
            Says::Gone(key) => {
                let before = self.things.remove(key);
                let change = before.as_ref().and_then(|before| before.stage.change());
                let made = change.is_some_and(|change| change.to.is_none());
                let told = made.then(|| over("Deleted", subject(key)));
                told.into_iter().collect()
            }
            Says::Certified(certificate) => {
                let text = format!("certificate for {}", certificate.name);
                vec![Line::status("Ordered", text).into()]
            }
            Says::Failed(failure) if failure.recovered() => {
                let text = format!("`{}` on {}", failure.unit, failure.host);
                vec![Line::status("Recovered", text).into()]
            }
            Says::Failed(failure) => {
                let Failure {
                    host,
                    unit,
                    result,
                    times,
                    ..
                } = failure;
                let often = match times {
                    0 | 1 => String::new(),
                    times => format!(", {times} times"),
                };
                vec![Line::error(format!("`{unit}` on {host} failed: {result}{often}")).into()]
            }
        }
    }
}

/// Returns what `status` tells after `before`: the declaration that the host now runs, and each
/// component that failed, or runs again.
fn runs(before: Option<&Status>, status: &Status) -> Vec<Told> {
    let mut told = Vec::new();
    if before.is_none_or(|before| before.digest != status.digest)
        && let Some(serial) = status.serial
    {
        told.push(over("Running", format!("{serial} on {}", status.host)));
    }
    for (component, state) in &status.components {
        let known = before.and_then(|before| before.components.get(component));
        if known != Some(state) {
            told.extend(runs_as(&status.host, component, known, state));
        }
    }
    told
}

/// Returns what the state `state` of `component` on `host` tells after the state `before`: a failure,
/// and that one is over.
fn runs_as(host: &Name, component: &Name, before: Option<&State>, state: &State) -> Option<Told> {
    let on = format!("`{component}` on {host}");
    match state {
        State::Restarting(ended) | State::Replacing(Some(ended)) => {
            Some(Line::warning(format!("{on} is started again: {ended}")).into())
        }
        State::Failed(reason) => Some(Line::error(format!("{on} failed: {reason}")).into()),
        State::Running => {
            let failed = matches!(
                before,
                Some(State::Restarting(_) | State::Replacing(Some(_)) | State::Failed(_))
            );
            failed.then(|| Line::status("Recovered", on).into())
        }
        State::Loading | State::Missing { .. } | State::Replacing(None) => None,
    }
}

/// Returns what `thing` tells after `before`: that a controller begins to change it, has changed
/// it, failed to, or refuses to. A controller itself tells nothing, as the thing that failed says
/// so.
fn makes(before: Option<&Thing>, thing: &Thing) -> Option<Told> {
    let known = before.is_some_and(|before| before.stage == thing.stage);
    if known || thing.key.thing.is_none() {
        return None;
    }
    let subject = subject(&thing.key);
    match &thing.stage {
        Stage::Making(change) => {
            let text = described(&thing.key, change);
            Some(Line::status(verbs(&thing.key, change).0, text).into())
        }
        Stage::Settled => {
            // A newer deploy took a change back that leaves the thing as it was.
            let before = before.filter(|before| before.found != thing.found)?;
            let change = before.stage.change()?;
            Some(over(verbs(&thing.key, change).1, subject))
        }
        Stage::Failing(_, reason) => {
            Some(Line::warning(format!("{subject}: {reason}; trying again")).into())
        }
        Stage::Refused(_, reason) => Some(Line::error(format!("{subject}: {reason}")).into()),
    }
}

/// Returns the verbs that tell `change`, of the thing `key`: as it begins, and once it is over.
fn verbs(key: &thing::Key, change: &Change) -> (&'static str, &'static str) {
    let own = key.thing.as_ref().is_some_and(|at| at.name == SYSTEM);
    match (&change.from, &change.to) {
        (_, Some(_)) if key.controller == BUILDER => ("Building", "Built"),
        (_, Some(_)) if own => ("Switching", "Switched"),
        (None, _) => ("Creating", "Created"),
        (Some(_), Some(_)) => ("Changing", "Changed"),
        (Some(_), None) => ("Deleting", "Deleted"),
    }
}

/// Returns `key` as a line names it: the thing, with its controller and place, or the controller,
/// with its host.
pub(crate) fn subject(key: &thing::Key) -> String {
    match &key.thing {
        Some(at) => format!("{} {}: {}", key.controller, at.place, at.name),
        None => format!("{} on {}", key.controller, key.host),
    }
}

/// The most characters that a line has of what a thing becomes.
const SHORT: usize = 100;

/// Returns `change`, of the thing `key`, as a line tells it: the thing, each field that it gets, or that
/// changes where it exists, and what is lost with it.
pub(crate) fn described(key: &thing::Key, change: &Change) -> String {
    let read =
        |text: &String| serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()));
    let becomes = match (change.from.as_ref().map(read), change.to.as_ref().map(read)) {
        (_, None) => Vec::new(),
        (None, Some(Value::Object(to))) => {
            let fields = to
                .iter()
                .map(|(name, value)| format!("{name} {}", plain(value)));
            fields.collect()
        }
        (None, Some(to)) => vec![plain(&to)],
        (Some(Value::Object(from)), Some(Value::Object(to))) => {
            let names: BTreeSet<&String> = from.keys().chain(to.keys()).collect();
            let changed = names
                .into_iter()
                .filter(|&name| from.get(name) != to.get(name));
            let fields = changed.map(|name| {
                let [from, to] = [&from, &to].map(|fields| fields.get(name));
                let [from, to] = [from, to].map(|value| value.map_or("none".to_owned(), plain));
                format!("{name} {from} -> {to}")
            });
            fields.collect()
        }
        (Some(from), Some(to)) => vec![format!("{} -> {}", plain(&from), plain(&to))],
    };
    let becomes = becomes.join(", ");
    let becomes = match becomes.char_indices().nth(SHORT) {
        Some((end, _)) => format!("{}…", &becomes[..end]),
        None => becomes,
    };
    let comma = if becomes.is_empty() { "" } else { ", " };
    format!("{}{comma}{becomes}{}", subject(key), change.loss())
}

/// Returns `value` as a person reads it: a text without quotes, and anything else as JSON.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use schema::Name;
    use schema::database::Position;
    use schema::thing::{At, Change, Key, Stage, Thing, Whose};

    use super::{Event, Says, Story};

    /// Returns what a story tells of `stages`, each of the same record as it is found, in turn, without
    /// styles.
    fn told(
        stages: impl IntoIterator<Item = Option<(Option<&'static str>, Stage)>>,
    ) -> Vec<(String, bool)> {
        let key = Key {
            host: schema::test::GUEST,
            controller: Name::from_static("cloudflare"),
            thing: Some(At {
                place: "example.org".to_owned(),
                name: "record www.example.org A".to_owned(),
            }),
        };
        let mut story = Story::default();
        let told = stages.into_iter().flat_map(|stage| {
            let says = match stage {
                None => Says::Gone(key.clone()),
                Some((found, stage)) => Says::Makes(Thing {
                    key: key.clone(),
                    serial: 1,
                    found: found.map(str::to_owned),
                    outputs: BTreeMap::new(),
                    whose: Whose::Ours,
                    stage,
                }),
            };
            story.tell(&Event {
                position: Position::ZERO,
                time: 0,
                cause: None,
                host: None,
                says,
            })
        });
        let plain = |line: String| anstream::adapter::strip_str(&line).to_string();
        let told = told.map(|told| (plain(told.line.to_string()), told.over));
        told.collect()
    }

    #[test]
    fn a_thing_tells_each_change_as_it_begins_fails_and_ends_and_nothing_twice() {
        let created = Change {
            to: Some(r#"{"content":"192.0.2.1","proxied":true}"#.to_owned()),
            ..Change::default()
        };
        let deleted = Change {
            from: created.to.clone(),
            ..Change::default()
        };
        let failing = Stage::Failing(created.clone(), "timed out".to_owned());
        let stages = [
            (None, Stage::Making(created.clone())),
            (None, failing.clone()),
            (None, failing),
            // Another deploy takes it back, and one more wants it again.
            (None, Stage::Settled),
            (None, Stage::Making(created)),
            (Some("made"), Stage::Settled),
            (Some("made"), Stage::Making(deleted)),
        ];
        let subject = "cloudflare example.org: record www.example.org A";
        let expected = [
            (
                format!("    Creating {subject}, content 192.0.2.1, proxied true"),
                false,
            ),
            (
                format!("warning: {subject}: timed out; trying again"),
                false,
            ),
            (
                format!("    Creating {subject}, content 192.0.2.1, proxied true"),
                false,
            ),
            (format!("     Created {subject}"), true),
            (format!("    Deleting {subject}"), false),
            (format!("     Deleted {subject}"), true),
        ];
        assert_eq!(told(stages.map(Some).into_iter().chain([None])), expected);
    }

    #[test]
    fn a_change_of_a_thing_that_exists_tells_what_differs() {
        let key = Key {
            host: schema::test::GUEST,
            controller: Name::from_static("google-cloud"),
            thing: Some(At {
                place: "acme".to_owned(),
                name: "machine web".to_owned(),
            }),
        };
        let change = Change {
            from: Some(r#"{"type":"small","zone":"a"}"#.to_owned()),
            to: Some(r#"{"type":"large","zone":"a"}"#.to_owned()),
            loses: None,
        };
        assert_eq!(
            super::described(&key, &change),
            "google-cloud acme: machine web, type small -> large"
        );
    }
}
