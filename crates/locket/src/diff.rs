//! What changes between two configurations.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::pending,
    io,
};

use anyhow::{Result, anyhow, bail, ensure};
use http::{Request, Response};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use locket_core::{
    App, AppName, AppendError, Argument, Author, Batch, Command, Configuration, Declared, Digest,
    Encoded, Entry, Event, Failed, HostName, Log, Machine, Output, Record, Running, Saved,
    SecretKey, Signed, Step, StepKind, System,
};
use locket_log::{Local, Store, storage};
use locket_runtime::{Body, Outside, Runtime, World, begin};

use crate::{host::PARTS, nix::short};

/// The parts of a host or an app, which are compared by name. The one without a name is the
/// component.
type Parts = BTreeMap<String, String>;

/// Returns the services and the secrets of a host.
pub(crate) fn host(system: &System) -> Parts {
    let archives = system.archives.iter().filter_map(|archive| {
        // `<hash>-unit-stalwart.service`
        let name = archive.path.file_name()?.to_str()?;
        let service = name.split_once("-unit-")?.1.strip_suffix(".service")?;
        Some((service.to_owned(), name.to_owned()))
    });
    let secrets = system.secrets.iter();
    archives.chain(secrets.map(|(name, it)| (format!("secret `{name}`"), it.to_string()))).collect()
}

/// Returns the component, the hosts, the event types and the arguments of an app.
pub(crate) fn app(app: &App, worlds: &BTreeMap<Digest, World>) -> Parts {
    let types = worlds.get(&app.component).into_iter().flat_map(|world| world.handles.keys());
    let types = types.map(|ty| format!("handles `{}`", ty.strip_suffix("@1").unwrap_or(ty)));
    let hosts = app.hosts.iter().map(|host| format!("on {host}"));
    let arguments = app.arguments.iter().map(|(name, it)| (format!("`{name}`"), format!("{it:?}")));
    let component = (String::new(), short(&app.component.to_string()).to_owned());
    let named = types.chain(hosts).map(|name| (name, String::new()));
    named.chain(arguments).chain([component]).collect()
}

/// Returns a line for each host or app that is added, removed or changed.
pub(crate) fn lines<N: Ord + ToString, T: PartialEq>(
    old: &BTreeMap<N, T>,
    new: &BTreeMap<N, T>,
    parts: impl Fn(&T) -> Parts,
) -> Vec<String> {
    let names: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    let line = |name: &N| match (name.to_string(), old.get(name), new.get(name)) {
        (name, None, _) => Some(format!("+ {name}")),
        (name, _, None) => Some(format!("- {name}")),
        (name, Some(old), Some(new)) => (old != new).then(|| {
            let changes = changes(&parts(old), &parts(new)).join(", ");
            let changes = if changes.is_empty() { "packages or files" } else { &changes };
            format!("~ {name:<12} {changes}")
        }),
    };
    names.into_iter().filter_map(line).collect()
}

fn changes(old: &Parts, new: &Parts) -> Vec<String> {
    let changed = new.iter().filter_map(|(name, value)| match old.get(name) {
        None => Some(format!("now also {name}")),
        Some(old) if old == value => None,
        Some(old) if name.is_empty() => Some(format!("{old} -> {value}")),
        Some(_) => Some(name.clone()),
    });
    let removed = old.keys().filter(|name| !new.contains_key(*name));
    changed.chain(removed.map(|name| format!("no longer {name}"))).collect()
}

/// Returns a line for each of the ids whose value `saved` is older than a day or missing.
// r[backup.age]
pub(crate) fn unsaved(ids: &[String], saved: &[Event], now: Timestamp) -> Vec<String> {
    let line = |id: &String| {
        let last = saved.iter().find(|event| event.key.id() == *id);
        let last = last.and_then(|event| event.decode::<Saved>().ok()?);
        let Some(Saved { time, .. }) = last else { return Some(format!("! {id:<12} never saved")) };
        let time = Timestamp::from_second(time.try_into().ok()?).ok()?;
        let text = TimeZone::system().to_datetime(time).strftime("%F %R");
        (now.duration_since(time) > SignedDuration::from_hours(24))
            .then(|| format!("! {id:<12} last saved {text}"))
    };
    ids.iter().filter_map(line).collect()
}

/// Returns the name of this process as a host.
pub(crate) fn this() -> HostName {
    "locket".parse().expect("this is a valid name")
}

/// Loads an app in this process, on a log in memory that contains `events`.
///
/// `key` decrypts the tokens of its accounts.
pub(crate) async fn load<O: Outside>(
    name: &AppName,
    component: &[u8],
    arguments: BTreeMap<String, Argument>,
    events: Vec<Event>,
    key: SecretKey,
    outside: O,
) -> Result<(Local, locket_runtime::App<Local, O>)> {
    let store = Store::open(storage("memory:///", None)?).await?;
    let log = store.log(Author::Host(this()));
    let world = World::of(component).map_err(|error| anyhow!("`{name}`: {error}"))?;
    let app = App { hosts: [this()].into(), component: log.store(component).await?, arguments };
    let mut batch = Batch::after(log.read(&[], None).await.position);
    batch.events.extend(events.into_iter().map(|event| (event.key, event.value)));
    let apps = [(name.clone(), app.clone())].into();
    begin(&log, &mut batch, &apps, &[(app.component, world)].into()).await;
    let declared = Encoded::new(&Declared { apps, ..Declared::default() });
    let next = Configuration { number: 1, hosts: BTreeMap::new(), declared, commit: String::new() };
    batch.publish("", Some(&Signed::new(&next, &key)));
    store.log(Author::Locket).append(batch).await?;
    let next = log.read(&[Signed::<Configuration>::key("")], None).await.events;
    let runtime = Runtime::new(this(), key, log.clone(), outside);
    let app = runtime.load(name.clone(), &app, &next[0]).await;
    Ok((log, app.map_err(|error| anyhow!("`{name}`: {error:#}"))?))
}

/// Returns the steps of a host to a system that it does not have, if each one succeeds.
///
/// An app that runs on `log` decides them. `is_same` returns whether the system that the host runs
/// has the same part.
pub(crate) async fn steps(
    log: &impl Log,
    host: &HostName,
    is_same: impl Fn(&str) -> bool,
) -> Result<Vec<&'static str>> {
    let running = |is_ready, ready| if is_ready { ready } else { Running::NeedsReboot };
    let (mut steps, mut tried, mut entry) = (Vec::new(), None, Entry::Missing);
    let mut runs = running(is_same(PARTS[3]), Running::Switchable);
    loop {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        batch.publish(host, Some(&Machine { number: 1, entry, running: runs, tried, error: None }));
        let position = match log.append(batch).await {
            Err(AppendError::Conflict) => continue,
            appended => appended?,
        };
        let page = log.read(&[Step::key(host), Failed::key("")], Some(position)).await;
        if let Some(Failed { reason }) = page.events.iter().find_map(|it| it.decode().ok()?) {
            bail!("the app that decides the steps of the hosts has failed: {reason}");
        }
        let Some(Step { kind, .. }) = page.events.iter().find_map(|it| it.decode().ok()?) else {
            return Ok(steps);
        };
        let step;
        (step, entry, runs) = match kind {
            StepKind::Copy => ("copy", Entry::Stored, runs),
            StepKind::Boot => ("boot", Entry::Next, runs),
            StepKind::Switch => {
                ("switch", entry, running(PARTS.into_iter().all(&is_same), Running::Wanted))
            }
            StepKind::Reboot => ("reboot", entry, Running::Wanted),
        };
        ensure!(!steps.contains(&step), "the step `{step}` of host `{host}` does not end");
        steps.push(step);
        tried = Some(kind);
    }
}

/// Has no network and no programs.
pub(crate) struct Nothing;

impl Outside for Nothing {
    async fn send(&self, _: Request<Body>) -> io::Result<Response<Body>> {
        pending().await
    }

    async fn run(&self, _: Command) -> Output {
        pending().await
    }

    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn seed(&self) -> [u8; 32] {
        [0; 32]
    }
}

#[cfg(test)]
mod tests {
    use locket_core::{Archive, Author, Encoded, Position, SecretKey};

    use super::*;

    fn names(names: &[(&str, &str)]) -> Parts {
        names.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
    }

    #[test]
    fn a_line_names_what_changes() {
        let old =
            names(&[("", "3f2a91c"), ("handles `order`", ""), ("`to`", "alice"), ("on a", "")]);
        let new =
            names(&[("", "9c1d07e"), ("handles `backup`", ""), ("`to`", "bob"), ("on a", "")]);
        let [old, new] = [[("a", 1), ("b", 1), ("c", 1)], [("b", 1), ("c", 2), ("d", 1)]]
            .map(|apps| apps.map(|(name, version)| (name.to_owned(), version)).into())
            .map(|apps: BTreeMap<String, i32>| (apps, [old.clone(), new.clone()]));
        let lines = lines(&old.0, &new.0, |version| old.1[usize::from(*version == 2)].clone());
        assert_eq!(
            lines,
            [
                "- a",
                "~ c            3f2a91c -> 9c1d07e, `to`, now also handles `backup`, \
                 no longer handles `order`",
                "+ d",
            ]
        );
    }

    // r[backup.age]
    #[test]
    fn a_line_names_what_is_not_saved() {
        let now = Timestamp::from_second(1_000_000).unwrap();
        let event = |id: &str, age: u64| Event {
            key: Saved::key(id),
            value: Some(Encoded::new(&Saved { time: 1_000_000 - age, size: 1 })),
            position: Position::from(1),
            time: now,
            author: Author::Locket,
        };
        let saved = [event("server", 86_400), event("server/mirror", 86_401)];
        let ids = ["laptop", "server", "server/mirror"].map(str::to_owned);
        let lines = unsaved(&ids, &saved, now);
        assert_eq!(lines[0], "! laptop       never saved");
        assert!(lines[1].starts_with("! server/mirror last saved 1970-01-1"), "{lines:?}");
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn a_host_changes_with_its_services() {
        let system = |hash: &str, units: &[&str]| System {
            id: SecretKey::from_bytes(&[1; 32]).public(),
            path: format!("/nix/store/{hash}-nixos").into(),
            cached: Vec::new(),
            archives: units
                .iter()
                .map(|unit| Archive {
                    path: format!("/nix/store/{unit}").into(),
                    contents: [0; 32].into(),
                })
                .collect(),
            secrets: BTreeMap::new(),
        };
        let line = |old, new| {
            let [old, new] = [old, new].map(|system| [("server", system)].into());
            lines(&old, &new, host)
        };
        let old = system("1", &["1-unit-mail.service", "1-unit-dbus.service", "1-etc"]);
        let new = system("2", &["2-unit-mail.service", "1-unit-dbus.service", "2-etc"]);
        assert_eq!(line(old.clone(), new), ["~ server       mail"]);
        assert_eq!(line(system("1", &[]), system("2", &[])), ["~ server       packages or files"]);
        assert_eq!(line(old.clone(), old), [""; 0]);
    }
}
