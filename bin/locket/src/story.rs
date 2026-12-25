//! What the hosts do, as they tell it in events: `diff`, `deploy` and `log` all tell a change with
//! these lines.

use std::collections::{BTreeMap, BTreeSet};

use anstream::adapter::strip_str;
use anyhow::Result;
use bytesize::ByteSize;
use futures::future::{FutureExt as _, select_all};
use manifest::Versions;
use schema::backup::Backup;
use schema::certificate::Certificate;
use schema::database::{Pages, Position, Record, Start};
use schema::declaration::{Declaration, Envelope};
use schema::kernel::{Component, State, Status};
use schema::nix::{BUILDER, SYSTEM, StorePath};
use schema::resource::{self, Change, Resource, Stage};
use schema::service::Failure;
use schema::{Error, Event as _, Name, TopicName, native};
use serde_json::Value;

use crate::line::Line;
use crate::locketd::Locketd;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Event {
    pub(crate) position: Position,
    pub(crate) time: u64,
    /// The event that it results from.
    pub(crate) cause: Option<Position>,
    /// The host whose component wrote it.
    pub(crate) host: Option<Name>,
    pub(crate) says: Says,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Says {
    Declared(Envelope),
    Runs(Status),
    Makes(Resource),
    Gone(resource::Key),
    Certified(Certificate),
    Failed(Failure),
    BackedUp(Backup),
}

impl Event {
    /// Returns the event, or `None` for one that this version does not read.
    fn read(topic: &TopicName, record: Record) -> Option<Event> {
        let says = match (&record.value, &record.key) {
            (Some(_), _) if *topic == Envelope::TOPIC => Says::Declared(read(&record)?),
            (Some(_), _) if *topic == Status::TOPIC => Says::Runs(read(&record)?),
            (Some(_), _) if *topic == Resource::TOPIC => Says::Makes(read(&record)?),
            (Some(_), _) if *topic == Certificate::TOPIC => Says::Certified(read(&record)?),
            (Some(_), _) if *topic == Failure::TOPIC => Says::Failed(read(&record)?),
            (Some(_), _) if *topic == Backup::TOPIC => Says::BackedUp(read(&record)?),
            (None, Some(key)) if *topic == Resource::TOPIC => Says::Gone(key.parse().ok()?),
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

    /// Returns whether the event happened on `host`, is about it, or concerns every host.
    pub(crate) fn concerns(&self, host: &Name) -> bool {
        let there = self.host.as_ref() == Some(host);
        match &self.says {
            Says::Declared(_) => true,
            Says::Makes(Resource { key, .. }) | Says::Gone(key) => {
                let place = key.resource.as_ref().map(|at| at.place.as_str());
                there || place == Some(host.as_str())
            }
            Says::Runs(_) | Says::Certified(_) | Says::Failed(_) | Says::BackedUp(_) => there,
        }
    }
}

fn read<E: schema::Event>(record: &Record) -> Option<E> {
    record.event().ok()?
}

/// The events of a topic from `start`. Where another log has taken the place of the one that was read, the
/// database refuses the position that was reached, and the topic is read from `start` again.
struct Reader {
    topic: TopicName,
    start: Start,
    pages: Pages<Locketd>,
}

impl Reader {
    /// Returns the next page's events, and whether it is the last for now. Cancel safe.
    async fn next(&mut self) -> Result<(Vec<Event>, bool)> {
        let page = match self.pages.next().await {
            Err(Error::Reject(_)) => {
                self.pages.begin(self.start);
                self.pages.next().await?
            }
            page => page?,
        };
        let events = page.events.into_iter();
        let events = events.filter_map(|record| Event::read(&self.topic, record));
        Ok((events.collect(), page.last))
    }
}

pub(crate) struct Events(Vec<Reader>);

impl Events {
    pub(crate) fn new(locketd: &Locketd, topics: &[TopicName], start: Start) -> Events {
        let reader = |topic: &TopicName| Reader {
            topic: topic.clone(),
            start,
            pages: Pages::new(locketd.clone(), topic.clone(), None, start),
        };
        Events(topics.iter().map(reader).collect())
    }

    pub(crate) async fn held(&mut self) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        for reader in &mut self.0 {
            loop {
                let (held, last) = reader.next().await?;
                events.extend(held);
                if last {
                    break;
                }
            }
        }
        events.sort_by_key(|event| event.position);
        Ok(events)
    }

    /// Returns the next events, once there are any. Cancel safe.
    pub(crate) async fn next(&mut self) -> Result<Vec<Event>> {
        loop {
            let next = self.0.iter_mut().map(|reader| reader.next().boxed());
            let (events, _) = select_all(next).await.0?;
            if !events.is_empty() {
                return Ok(events);
            }
        }
    }
}

/// What the events so far say, against which the next is told.
#[derive(Debug, Default)]
pub(crate) struct Story {
    pub(crate) statuses: BTreeMap<Name, Status>,
    pub(crate) resources: BTreeMap<resource::Key, Resource>,
    /// When the newest backup of each host was made.
    pub(crate) backups: BTreeMap<Name, u64>,
}

/// What a deploy brings the hosts to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Goal<'a> {
    pub(crate) envelope: &'a Envelope,
    pub(crate) declaration: &'a Declaration,
    pub(crate) versions: &'a Versions,
}

impl Goal<'_> {
    /// Returns each component that `host` runs, with its version, as [`Component::version`].
    fn components(&self, host: &Name) -> impl Iterator<Item = (&Name, Option<&StorePath>)> {
        let natives = self.declaration.runs(host).map(|(name, _)| name);
        let natives = natives.filter(|name| native::is(name));
        let versions = self.versions.get(host).into_iter().flatten();
        let versions = versions.map(|(name, version)| (name, Some(version)));
        natives.map(|name| (name, None)).chain(versions)
    }

    /// Returns the state of each component of the deploy that `status` says its host runs, or `None` for one
    /// that is not there yet.
    pub(crate) fn states<'a>(
        &'a self,
        status: &'a Status,
    ) -> impl Iterator<Item = (&'a Name, Option<&'a State>)> {
        self.components(&status.host).map(move |(name, version)| {
            let runs = status.components.get(name);
            let runs = runs.filter(|it| it.version.as_ref() == version);
            (name, runs.map(|it| &it.state))
        })
    }
}

/// How far a host is with a deploy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Phase {
    Runs,
    /// What it does before it runs the deploy, or waits for.
    Moves(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Told {
    pub(crate) line: Line,
    /// Whether it says only that what another line told the beginning of is over.
    pub(crate) over: bool,
}

impl From<Line> for Told {
    fn from(line: Line) -> Told {
        Told { line, over: false }
    }
}

fn over(verb: &'static str, text: String) -> Told {
    let line = Line::status(verb, text);
    Told { line, over: true }
}

/// How many of the last lines that a failed service wrote are told with its failure.
const WRITTEN: usize = 5;

impl Story {
    /// Returns what `event` tells: nothing where it only says again what is known.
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
            Says::Makes(resource) => {
                let before = self
                    .resources
                    .insert(resource.key.clone(), resource.clone());
                makes(before.as_ref(), resource).into_iter().collect()
            }
            Says::Gone(key) => {
                let stage = self.resources.remove(key).map(|before| before.stage);
                let made = stage.as_ref().and_then(|stage| match stage {
                    // What it became is the locket's no more.
                    Stage::Making { change } if change.from.is_some() => Some(change),
                    stage => stage.change().filter(|change| change.to.is_none()),
                });
                let told = made.map(|change| over(verbs(key, change).1, subject(key)));
                told.into_iter().collect()
            }
            Says::Certified(certificate) => {
                let text = format!("certificate for {}", certificate.name);
                vec![Line::status("Ordered", text).into()]
            }
            Says::BackedUp(backup) => {
                self.backups.insert(backup.host.clone(), backup.time);
                let [bytes, added, size] =
                    [backup.bytes, backup.added, backup.size].map(ByteSize::b);
                let text = format!(
                    "{}, {} files with {bytes}: {added} are new, and the repository has {size}",
                    backup.host, backup.files
                );
                vec![Line::status("Backed up", text).into()]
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
                    lines,
                    ..
                } = failure;
                let often = match times {
                    0 | 1 => String::new(),
                    times => format!(", {times} times"),
                };
                let mut lines: Vec<&str> = lines.lines().rev().take(WRITTEN).collect();
                lines.reverse();
                let written = lines
                    .iter()
                    .map(|line| format!("\n    {}", strip_str(line)));
                let written: String = written.collect();
                let text = format!("`{unit}` on {host} failed: {result}{often}{written}");
                vec![Line::error(text).into()]
            }
        }
    }

    /// Returns how far each host is with the deploy `goal`.
    pub(crate) fn phases(&self, goal: Goal<'_>) -> Vec<(Name, Phase)> {
        let hosts = goal.declaration.hosts.keys();
        let phases = hosts.map(|host| (host.clone(), self.phase(goal, host)));
        phases.collect()
    }

    /// Returns a line for each host that does not run the deploy.
    pub(crate) fn lags(&self, goal: Goal<'_>) -> Vec<Line> {
        let phases = self.phases(goal).into_iter();
        let lags = phases.filter_map(|(host, phase)| match phase {
            Phase::Runs => None,
            Phase::Moves(why) | Phase::Failed(why) => {
                Some(Line::warning(format!("{host} does not run it yet: {why}")))
            }
        });
        lags.collect()
    }

    /// Returns how far `controller` on `host` is with the deploy.
    pub(crate) fn stage(
        &self,
        envelope: &Envelope,
        host: &Name,
        controller: &Name,
    ) -> Option<&Stage> {
        let own = resource::Key {
            host: host.clone(),
            controller: controller.clone(),
            resource: None,
        };
        let newest = self.resources.get(&own);
        let newest = newest.filter(|newest| newest.serial >= envelope.serial);
        newest.map(|newest| &newest.stage)
    }

    /// Returns what is being made on `host` for the deploy, first its system, and why that fails if it does.
    fn making(&self, envelope: &Envelope, host: &Name) -> Option<String> {
        let resources = self.resources.values();
        let resources = resources.filter(|it| it.key.host == *host && it.serial >= envelope.serial);
        let made = resources.filter_map(|Resource { key, stage, .. }| {
            let made = match stage {
                Stage::Making { change } => described(key, change),
                Stage::Failing { change, why } => format!("{}: {why}", described(key, change)),
                Stage::Settled | Stage::Refused { .. } | Stage::Unknown => return None,
            };
            Some((key.resource.as_ref()?.name != SYSTEM, made))
        });
        made.min().map(|(_, made)| made)
    }

    fn phase(&self, goal: Goal<'_>, host: &Name) -> Phase {
        let Goal {
            envelope,
            declaration,
            ..
        } = goal;
        let refused = |host| {
            let mut controllers = declaration.controllers(host);
            controllers.find_map(|controller| match self.stage(envelope, host, controller)? {
                Stage::Refused { why, .. } => Some(format!("{controller}: {why}")),
                _ => None,
            })
        };
        // A host whose kernel does not start under its new system says so through its controller
        // alone.
        if let Some(why) = refused(host) {
            return Phase::Failed(why);
        }
        let Some(status) = self.statuses.get(host) else {
            // Its machine is a controller's to create, and does not come once that is refused.
            if declaration.hosts.keys().any(|host| refused(host).is_some()) {
                return Phase::Failed("it has never started".to_owned());
            }
            let why = match self.statuses.is_empty() {
                true => "nothing is known of it, as the database does not answer",
                false => "it was never heard of, as it is off or has no credential of this locket",
            };
            return Phase::Moves(why.to_owned());
        };
        if status.digest.as_ref() != Some(&envelope.digest) {
            return Phase::Moves(match status.serial {
                Some(serial) => format!("it runs {serial}"),
                None => "it has no declaration".to_owned(),
            });
        }
        for (name, state) in goal.states(status) {
            if let Some(State::Restarting { why: ended } | State::Replacing { why: Some(ended) }) =
                state
            {
                return Phase::Failed(format!("`{name}` does not start: {ended}"));
            }
        }
        for controller in declaration.controllers(host) {
            let why = match self.stage(envelope, host, controller) {
                Some(Stage::Settled) => continue,
                Some(Stage::Failing { why, .. }) => format!("{controller}: {why}"),
                _ => format!("{controller} is at work"),
            };
            return Phase::Moves(self.making(envelope, host).unwrap_or(why));
        }
        let mut states = goal.states(status);
        match states.find(|(_, state)| *state != Some(&State::Running)) {
            Some((name, _)) => Phase::Moves(format!("`{name}` is loading")),
            None => Phase::Runs,
        }
    }
}

fn runs(before: Option<&Status>, status: &Status) -> Vec<Told> {
    let mut told = Vec::new();
    if before.is_none_or(|before| before.digest != status.digest)
        && let Some(serial) = status.serial
    {
        told.push(over("Running", format!("{serial} on {}", status.host)));
    }
    for (name, Component { state, .. }) in &status.components {
        let known = before.and_then(|before| before.components.get(name));
        let known = known.map(|known| &known.state);
        if known != Some(state) {
            told.extend(runs_as(&status.host, name, known, state));
        }
    }
    told
}

fn runs_as(host: &Name, component: &Name, before: Option<&State>, state: &State) -> Option<Told> {
    let on = format!("`{component}` on {host}");
    match state {
        State::Restarting { why: ended } | State::Replacing { why: Some(ended) } => {
            Some(Line::warning(format!("{on} is started again: {ended}")).into())
        }
        State::Running => {
            let failed = matches!(
                before,
                Some(State::Restarting { .. } | State::Replacing { why: Some(_) })
            );
            failed.then(|| Line::status("Recovered", on).into())
        }
        State::Loading | State::Replacing { why: None } | State::Unknown => None,
    }
}

fn makes(before: Option<&Resource>, resource: &Resource) -> Option<Told> {
    let known = before.is_some_and(|before| before.stage == resource.stage);
    if known || resource.key.resource.is_none() {
        return None;
    }
    let subject = subject(&resource.key);
    match &resource.stage {
        Stage::Making { change } => {
            let text = described(&resource.key, change);
            Some(Line::status(verbs(&resource.key, change).0, text).into())
        }
        Stage::Settled => {
            // A newer deploy took a change back that leaves the resource as it was.
            let before = before.filter(|before| before.found != resource.found)?;
            match &before.stage {
                Stage::Making { change } | Stage::Failing { change, .. } => {
                    Some(over(verbs(&resource.key, change).1, subject))
                }
                // Its refusal has said what became of it.
                Stage::Refused { .. } | Stage::Settled | Stage::Unknown => None,
            }
        }
        Stage::Failing { why, .. } => Some(failing(&resource.key, why).into()),
        Stage::Refused { why, .. } => Some(Line::error(format!("{subject}: {why}")).into()),
        Stage::Unknown => Some(untold(&subject).into()),
    }
}

/// Returns the line for `subject`, of which a later release says what this one does not know.
pub(crate) fn untold(subject: &str) -> Line {
    Line::warning(format!(
        "{subject}: a later release of locket says of it what this one does not know"
    ))
}

pub(crate) fn failing(key: &resource::Key, why: &str) -> Line {
    Line::warning(format!("{}: {why}; trying again", subject(key)))
}

/// The verb as a change begins, and once it is over.
fn verbs(key: &resource::Key, change: &Change) -> (&'static str, &'static str) {
    let own = key.resource.as_ref().is_some_and(|at| at.name == SYSTEM);
    match (&change.from, &change.to) {
        (_, Some(_)) if key.controller == BUILDER => ("Building", "Built"),
        (_, Some(_)) if own => ("Switching", "Switched"),
        (None, _) => ("Creating", "Created"),
        (Some(_), Some(_)) => ("Changing", "Changed"),
        (Some(_), None) => ("Deleting", "Deleted"),
    }
}

/// Returns the name that a person gives the resource `key`, where no other resource beside it has the same.
pub(crate) fn short(key: &resource::Key) -> String {
    match &key.resource {
        Some(at) if at.name == SYSTEM => format!("{SYSTEM} {}", at.place),
        Some(at) => at.name.clone(),
        None => subject(key),
    }
}

pub(crate) fn subject(key: &resource::Key) -> String {
    match &key.resource {
        Some(at) => format!("{} {}: {}", key.controller, at.place, at.name),
        None => format!("{} on {}", key.controller, key.host),
    }
}

/// The most characters of what a resource becomes.
const SHORT: usize = 100;

/// Returns `change` as a line tells it: the resource, each field that it gets or that changes, what the host
/// runs first, and what is lost with it.
pub(crate) fn described(key: &resource::Key, change: &Change) -> String {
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
            let names = from.keys().chain(to.keys());
            let names: BTreeSet<_> = names.map(|name| (name != "runs", name)).collect();
            let changed = names
                .into_iter()
                .map(|(_, name)| name)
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

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use schema::Name;
    use schema::database::Position;
    use schema::resource::{At, Change, Key, Resource, Stage};

    use super::{Event, Says, Story};

    fn told(
        stages: impl IntoIterator<Item = Option<(Option<&'static str>, Stage)>>,
    ) -> Vec<(String, bool)> {
        let key = Key {
            host: schema::test::VM,
            controller: Name::from_static("cloudflare"),
            resource: Some(At {
                place: "example.org".to_owned(),
                name: "record www.example.org A".to_owned(),
            }),
        };
        let mut story = Story::default();
        let told = stages.into_iter().flat_map(|stage| {
            let says = match stage {
                None => Says::Gone(key.clone()),
                Some((found, stage)) => Says::Makes(Resource {
                    key: key.clone(),
                    serial: 1,
                    found: found.map(str::to_owned),
                    ours: true,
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
    fn a_change_that_is_refused_halfway_is_not_told_as_made() {
        let refused = Stage::Refused {
            change: Change::default(),
            why: "created, but does not start".to_owned(),
        };
        let stages = [(None, refused), (Some("off"), Stage::Settled)];
        let subject = "cloudflare example.org: record www.example.org A";
        let expected = [(
            format!("error: {subject}: created, but does not start"),
            false,
        )];
        assert_eq!(told(stages.map(Some)), expected);
    }

    #[test]
    fn a_resource_tells_each_change_as_it_begins_fails_and_ends_and_nothing_twice() {
        let created = Change {
            to: Some(r#"{"content":"192.0.2.1","proxied":true}"#.to_owned()),
            ..Change::default()
        };
        let deleted = Change {
            from: created.to.clone(),
            ..Change::default()
        };
        let failing = Stage::Failing {
            change: created.clone(),
            why: "timed out".to_owned(),
        };
        let stages = [
            (
                None,
                Stage::Making {
                    change: created.clone(),
                },
            ),
            (None, failing.clone()),
            (None, failing),
            // Another deploy takes it back, and one more wants it again.
            (None, Stage::Settled),
            (None, Stage::Making { change: created }),
            (Some("made"), Stage::Settled),
            (Some("made"), Stage::Making { change: deleted }),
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
    fn a_resource_that_a_change_makes_somebody_elses_is_told_as_changed() {
        let change = Change {
            from: Some(r#"{"owner":"this locket"}"#.to_owned()),
            to: Some(r#"{"owner":"nobody"}"#.to_owned()),
            ..Change::default()
        };
        let stages = [Some((Some("made"), Stage::Making { change })), None];
        let subject = "cloudflare example.org: record www.example.org A";
        let expected = [
            (
                format!("    Changing {subject}, owner this locket -> nobody"),
                false,
            ),
            (format!("     Changed {subject}"), true),
        ];
        assert_eq!(told(stages), expected);
    }

    #[test]
    fn a_change_of_a_resource_that_exists_tells_what_differs() {
        let key = Key {
            host: schema::test::VM,
            controller: Name::from_static("google-cloud"),
            resource: Some(At {
                place: "acme".to_owned(),
                name: "machine web".to_owned(),
            }),
        };
        let change = Change {
            from: Some(r#"{"type":"small","zone":"a"}"#.to_owned()),
            to: Some(r#"{"type":"large","zone":"a"}"#.to_owned()),
            ..Change::default()
        };
        assert_eq!(
            super::described(&key, &change),
            "google-cloud acme: machine web, type small -> large"
        );
    }
}
