//! What changes between two configurations.

use std::collections::{BTreeMap, BTreeSet};

use locket_core::{App, Digest, System};
use locket_runtime::World;

use crate::nix::short;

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

#[cfg(test)]
mod tests {
    use locket_core::{Archive, SecretKey};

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
