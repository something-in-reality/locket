//! What changes between two configurations.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use anstream::adapter::strip_str;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use locket_core::{App, Digest, Event, HostName, Outcome, Record, Saved, Switched, System};
use locket_runtime::World;

use crate::nix::short;

/// The parts of a host or an app, which are compared by name. The one without a name is the
/// component.
type Parts = BTreeMap<String, String>;

/// Returns what changes on a host, and whether it restarts. `boot` contains the paths of the new
/// system that only a boot replaces.
pub(crate) fn host(old: &System, new: &System, boot: &[PathBuf]) -> String {
    // The old system references each of its own, and need not be in a store that this machine reaches.
    let known = old.archives.iter().map(|it| &it.path).chain(&old.cached);
    let restarts = boot.iter().any(|path| known.clone().all(|known| !path.starts_with(known)));
    changes(&services(old), &services(new)) + if restarts { "; restarts" } else { "" }
}

/// Returns the services and the secrets of a host.
fn services(system: &System) -> Parts {
    let archives = system.archives.iter().filter_map(|archive| {
        // `<hash>-unit-stalwart.service`
        let name = archive.path.file_name()?.to_str()?;
        let service = name.split_once("-unit-")?.1.strip_suffix(".service")?;
        Some((service.to_owned(), name.to_owned()))
    });
    let secrets = system.secrets.iter();
    archives.chain(secrets.map(|(name, it)| (format!("secret `{name}`"), it.to_string()))).collect()
}

/// Returns what changes in an app.
pub(crate) fn app(old: &App, new: &App, worlds: &BTreeMap<Digest, World>) -> String {
    let [old, new] = [old, new].map(|app| arguments(app, worlds));
    changes(&old, &new)
}

/// Returns the component, the hosts, the event types and the arguments of an app.
fn arguments(app: &App, worlds: &BTreeMap<Digest, World>) -> Parts {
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
    changes: impl Fn(&N, &T, &T) -> String,
) -> Vec<String> {
    let names: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    let line = |name: &N| match (old.get(name), new.get(name)) {
        (None, _) => Some(format!("+ {}", name.to_string())),
        (_, None) => Some(format!("- {}", name.to_string())),
        (Some(old), Some(new)) => {
            (old != new).then(|| format!("~ {:<12} {}", name.to_string(), changes(name, old, new)))
        }
    };
    names.into_iter().filter_map(line).collect()
}

fn changes(old: &Parts, new: &Parts) -> String {
    let changed = new.iter().filter_map(|(name, value)| match old.get(name) {
        None => Some(format!("now also {name}")),
        Some(old) if old == value => None,
        Some(old) if name.is_empty() => Some(format!("{old} -> {value}")),
        Some(_) => Some(name.clone()),
    });
    let removed = old.keys().filter(|name| !new.contains_key(*name));
    let all = changed.chain(removed.map(|name| format!("no longer {name}"))).collect::<Vec<_>>();
    if all.is_empty() { "packages or files".into() } else { all.join(", ") }
}

/// Returns a line for each of the ids whose value `saved` is older than a day or missing.
// r[backup.age]
pub(crate) fn unsaved(ids: &[String], saved: &[Event], now: Timestamp) -> Vec<String> {
    let line = |id: &String| {
        let last = saved.iter().find(|event| event.key == Saved::key(id));
        let last = last.and_then(|event| event.decode::<Saved>().ok()?);
        let Some(Saved { time, .. }) = last else { return Some(format!("! {id:<12} never saved")) };
        let time = Timestamp::from_second(time.try_into().ok()?).ok()?;
        let text = TimeZone::system().to_datetime(time).strftime("%F %R");
        (now.duration_since(time) > SignedDuration::from_hours(24))
            .then(|| format!("! {id:<12} last saved {text}"))
    };
    ids.iter().filter_map(line).collect()
}

/// Returns what a switch has come to as a text.
pub(crate) fn outcome(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Switched => "switched".to_owned(),
        Outcome::Pending => "reboots when nobody is logged in".to_owned(),
        Outcome::Failed(why) => format!("failed to switch: {why}"),
        Outcome::CameBack(why) => format!("came back to its previous system: {why}"),
    }
}

/// Returns a line for each of the hosts that has not switched to the deployment `number`.
// r[deploy.outcome]
pub(crate) fn behind<'a>(
    hosts: impl Iterator<Item = &'a HostName>,
    switched: &[Event],
    number: u64,
) -> Vec<String> {
    let line = |host: &HostName| {
        let last = switched.iter().find(|event| event.key == Switched::key(host));
        let last = last.and_then(|event| event.decode::<Switched>().ok()?);
        let text = match last.filter(|it| it.number == number).map(|it| it.outcome) {
            Some(Outcome::Switched) => return None,
            Some(it) => strip_str(&outcome(&it)).to_string(),
            None => "has not switched yet".to_owned(),
        };
        Some(format!("! {:<12} {}", host.to_string(), text.lines().next().unwrap_or_default()))
    };
    hosts.filter_map(line).collect()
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
        let [before, after] = &old.1;
        let lines = lines(&old.0, &new.0, |_, _, _| changes(before, after));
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
    fn a_line_names_the_services_and_whether_the_host_restarts() {
        let path = |name: &str| PathBuf::from(format!("/nix/store/{name}"));
        // The public cache has the kernel.
        let system = |id: &str, names: &[&str]| System {
            id: SecretKey::from_bytes(&[1; 32]).public(),
            path: path(id),
            cached: vec![path("1-linux")],
            archives: names
                .iter()
                .map(|name| Archive { path: path(name), contents: [0; 32].into() })
                .collect(),
            secrets: BTreeMap::new(),
        };
        let line = |old, new, boot: &[&str]| {
            let [old, new] = [old, new].map(|system| [("server", system)].into());
            let boot = boot.iter().map(|name| path(name)).collect::<Vec<_>>();
            lines(&old, &new, |_, old, new| host(old, new, &boot))
        };
        let old = system("1", &["1-unit-mail.service", "1-unit-dbus.service", "1-initrd"]);
        let new = system("2", &["2-unit-mail.service", "1-unit-dbus.service", "1-initrd"]);
        let same = ["1-linux/Image", "1-initrd/initrd"];
        assert_eq!(line(old.clone(), new.clone(), &same), ["~ server       mail"]);
        for boot in [["2-linux/Image", "1-initrd/initrd"], ["1-linux/Image", "2-initrd/initrd"]] {
            assert_eq!(line(old.clone(), new.clone(), &boot), ["~ server       mail; restarts"]);
        }
        let [one, two] = ["1", "2"].map(|id| system(id, &[]));
        assert_eq!(line(one.clone(), two, &[]), ["~ server       packages or files"]);
        assert_eq!(line(one.clone(), one, &[]), [""; 0]);
    }
}
