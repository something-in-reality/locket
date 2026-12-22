//! The change that a deploy makes: the locket's files as nix evaluates them ([`Evaluated`]), the
//! declaration that they make, and how it differs from another ([`changes`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::Result;
use identity::{Root, Seed};
use manifest::{Definition, Files, Flake, Manifest, Note, Printed};
use schema::Name;
use schema::declaration::{Component, Declaration, Host, Instance, Source};

use crate::line::{Line, Mark};
use crate::{Machine, Refusal, files};

/// The locket's files, and what nix evaluates them to.
#[derive(Debug)]
pub(crate) struct Evaluated {
    /// The locket's directory.
    pub(crate) directory: PathBuf,
    /// Its files.
    pub(crate) files: Files,
    /// The locket and each of its hosts, as nix printed them.
    pub(crate) printed: Printed,
    /// Each app, as its flake evaluates.
    pub(crate) apps: BTreeMap<Name, Flake>,
    /// Each component of this build's release.
    pub(crate) release: BTreeMap<Name, Definition>,
}

impl Evaluated {
    /// Evaluates the files that `within` finds with nix on `machine`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`files::directory`] and of [`files::read`], [`Refusal::Nix`] if nix
    /// fails, and an error if the release cannot be read.
    pub(crate) async fn read(machine: &Machine, within: Option<&Path>) -> Result<Evaluated> {
        let directory = files::directory(machine, within)?;
        let nix = machine.nix();
        let printed = nix.evaluate(&directory).await.map_err(Refusal::Nix)?;
        let apps = printed.apps.iter();
        let apps = apps.map(|(name, input)| Ok((name.clone(), nix.app(name, input)?)));
        let apps = apps.collect::<Result<_, _>>().map_err(Refusal::Nix)?;
        Ok(Evaluated {
            files: files::read(&directory, printed.locket.clone())?,
            directory,
            printed,
            apps,
            release: machine.release.clone()?.definitions()?,
        })
    }

    /// Returns the declaration that the files make after `before`, which keeps what only the locket's
    /// key makes of each host that is in both, and what the person ought to know of the files. What is
    /// new needs the key, `root`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Manifest::declare`].
    pub(crate) fn declare(
        &self,
        root: Option<&Seed<Root>>,
        before: Option<&Declaration>,
    ) -> Result<(Declaration, Vec<Note>), manifest::Error> {
        let manifest = Manifest::new(&self.files, &self.release, &self.printed, &self.apps);
        let declared = manifest.declare(root, before)?;
        Ok((declared.declaration, declared.notes))
    }
}

/// Returns each way in which `to` differs from `from`, a line each: each component that becomes `root`
/// on its hosts, or no longer is, then what is new, gone or changed. There is none only if the two are
/// the same but for their serials.
pub(crate) fn changes(from: &Declaration, to: &Declaration) -> Vec<Line> {
    let mut lines = roots(from, to);
    let hosts = (&from.hosts, &to.hosts);
    lines.extend(compared("host", hosts, host));
    let components = (&from.components, &to.components);
    lines.extend(compared("component", components, component));
    let none = BTreeMap::new();
    for vendor in from
        .accounts
        .keys()
        .chain(to.accounts.keys())
        .collect::<BTreeSet<_>>()
    {
        let accounts = [from, to].map(|it| it.accounts.get(vendor).unwrap_or(&none));
        let options = |_: &String, _: &String| vec!["options".to_owned()];
        let what = format!("account {vendor}");
        lines.extend(compared(&what, (accounts[0], accounts[1]), options));
    }
    let places = [
        ("database", Some(&from.database), Some(&to.database)),
        ("builder", Some(&from.builder.host), Some(&to.builder.host)),
        ("edge", from.edge.as_ref(), to.edge.as_ref()),
    ];
    let moved = places.into_iter().filter(|(_, from, to)| from != to);
    lines.extend(moved.map(|(what, _, to)| {
        let to = to.map_or("none", Name::as_str);
        Line::change(Mark::Change, format!("{what}: {to}"))
    }));
    let same = || {
        let serial = to.serial;
        let from = Declaration {
            serial,
            ..from.clone()
        };
        from == *to
    };
    if lines.is_empty() && !same() {
        lines.push(Line::change(Mark::Change, format!("locket {}", to.locket)));
    }
    lines
}

/// Returns a line for each component that is `root` on its hosts
/// ([`World::is_root`](schema::declaration::World::is_root)) in one of the two alone: it can do anything
/// that they can.
fn roots(from: &Declaration, to: &Declaration) -> Vec<Line> {
    let [old, new] = [from, to].map(|declaration| -> BTreeSet<&Name> {
        let components = declaration.components.iter();
        let roots = components.filter(|(_, component)| component.instance.world.is_root());
        roots.map(|(name, _)| name).collect()
    });
    let line = |mark, name| Line::change(mark, format!("component {name}: root"));
    let gained = new.difference(&old).map(|name| line(Mark::New, name));
    let lost = old.difference(&new).map(|name| line(Mark::Remove, name));
    gained.chain(lost).collect()
}

/// Returns a line for each entry of the two maps that is new or gone, and one for each way in which an
/// entry of both differs, as `differs` says it, or one for the entry where it says none. `what` is what
/// each is called before its name.
fn compared<K: Ord + fmt::Display, V: PartialEq>(
    what: &str,
    (from, to): (&BTreeMap<K, V>, &BTreeMap<K, V>),
    differs: impl Fn(&V, &V) -> Vec<String>,
) -> Vec<Line> {
    let names: BTreeSet<&K> = from.keys().chain(to.keys()).collect();
    let lines = names.into_iter().flat_map(|name| {
        let named = format!("{what} {name}");
        let mark = match (from.get(name), to.get(name)) {
            (Some(from), Some(to)) if from == to => return Vec::new(),
            (Some(from), Some(to)) => {
                let how = differs(from, to).into_iter();
                let how = how.map(|how| Line::change(Mark::Change, format!("{named}: {how}")));
                let how: Vec<Line> = how.collect();
                if !how.is_empty() {
                    return how;
                }
                Mark::Change
            }
            (None, _) => Mark::New,
            (Some(_), None) => Mark::Remove,
        };
        vec![Line::change(mark, named)]
    });
    lines.collect()
}

/// Returns how `to` differs from `from`, the same host before: its system, its machine, whom it has, and
/// what it serves and places.
fn host(from: &Host, to: &Host) -> Vec<String> {
    let mut how = Vec::new();
    let system = |host: &Host| host.system.as_ref().map(|system| system.path.clone());
    if system(from) != system(to) {
        how.push(match system(to) {
            Some(system) => format!("system {}", system.name()),
            None => "its image's system".to_owned(),
        });
    }
    if from.machine != to.machine {
        how.push("machine".to_owned());
    }
    how.extend(listed("user", &from.users, &to.users));
    how.extend(entries("bucket", &from.buckets, &to.buckets));
    how.extend(entries("hostname", &from.serve, &to.serve));
    how.extend(entries("records of", &from.records, &to.records));
    how.extend(entries("egress of", &from.egress, &to.egress));
    how
}

/// Returns how `to` differs from `from`, the same component before: what it runs, where, and with what.
fn component(from: &Component, to: &Component) -> Vec<String> {
    let mut how = Vec::new();
    let (old, new) = (&from.instance, &to.instance);
    if old.source != new.source {
        how.push(match &new.source {
            Source::Store(built) => format!("build {}", built.path.name()),
            Source::Release => "the release's".to_owned(),
            Source::Native => "the kernel's".to_owned(),
        });
    }
    how.extend(listed("host", &from.hosts, &to.hosts));
    how.extend(listed("hostname", &from.hostnames, &to.hostnames));
    how.extend(entries("topic", &from.topics, &to.topics));
    how.extend(entries("secret", &from.sealed, &to.sealed));
    let settings = |instance: &Instance| {
        let settings = instance.settings.iter();
        settings
            .map(|(name, value)| format!("{name} = {value}"))
            .collect::<Vec<_>>()
    };
    how.extend(listed("setting", &settings(old), &settings(new)));
    if old.memory != new.memory {
        how.push("memory".to_owned());
    }
    how
}

/// Returns `+<what> <name>` for each name of `to` that `from` lacks, and `-<what> <name>` for each of
/// `from` that `to` lacks.
fn listed<T: Ord + fmt::Display>(
    what: &str,
    from: impl IntoIterator<Item = T>,
    to: impl IntoIterator<Item = T>,
) -> Vec<String> {
    let [from, to]: [BTreeSet<T>; 2] = [from.into_iter().collect(), to.into_iter().collect()];
    let new = to.difference(&from).map(|name| format!("+{what} {name}"));
    let gone = from.difference(&to).map(|name| format!("-{what} {name}"));
    new.chain(gone).collect()
}

/// Returns `+<what> <name>` for each entry of `to` that `from` lacks, `-<what> <name>` for each of `from`
/// that `to` lacks, and `~<what> <name>` for each of both that differs.
fn entries<K: Ord + fmt::Display, V: PartialEq>(
    what: &str,
    from: &BTreeMap<K, V>,
    to: &BTreeMap<K, V>,
) -> Vec<String> {
    let differs = from.iter().filter(|(name, value)| {
        let other = to.get(name);
        other.is_some_and(|other| other != *value)
    });
    let differs = differs.map(|(name, _)| format!("~{what} {name}"));
    let mut entries = listed(what, from.keys(), to.keys());
    entries.extend(differs);
    entries
}

#[cfg(test)]
mod tests {
    use schema::Retention;
    use schema::interface::programs;
    use schema::test::{GUEST, LAPTOP, SITE};

    use super::*;

    /// Returns the lines of what `change` changes of the canonical declaration, without their styles.
    fn shown(change: impl FnOnce(&mut Declaration)) -> Vec<String> {
        let running = schema::test::declaration();
        let mut declaration = running.clone();
        change(&mut declaration);
        plain(&changes(&running, &declaration))
    }

    /// Returns `lines` without their styles.
    fn plain(lines: &[Line]) -> Vec<String> {
        let lines = lines.iter().map(ToString::to_string);
        let lines = lines.map(|line| anstream::adapter::strip_str(&line).to_string());
        lines.collect()
    }

    #[test]
    fn a_component_that_becomes_root_or_no_longer_is_has_a_line_of_its_own() {
        let root = |declaration: &mut Declaration| {
            let site = declaration.components.get_mut(&SITE).expect("site");
            site.instance.world.imports.push(programs::UNSAFE);
        };
        assert_eq!(shown(root), ["+ component site: root", "~ component site"]);
        let running = schema::test::declaration();
        let mut before = running.clone();
        root(&mut before);
        assert_eq!(
            plain(&changes(&before, &running)),
            ["- component site: root", "~ component site"]
        );
    }

    #[test]
    fn a_change_names_what_differs_of_each_part_and_nothing_else() {
        let mut running = schema::test::declaration();
        let zones = |zones: &[&str]| {
            let zones = zones.iter();
            let zones = zones.map(|zone| ((*zone).to_owned(), "{}".to_owned()));
            [(Name::from_static("cloudflare"), zones.collect())].into()
        };
        running.accounts = zones(&["example.com"]);
        let topic = "notes.note.v1".parse().expect("a topic");
        let site = running.components.get_mut(&SITE).expect("site");
        site.topics.insert(topic, Retention::Forever);
        let mut declaration = running.clone();
        declaration.serial += 1;
        assert_eq!(
            plain(&changes(&running, &declaration)),
            Vec::<String>::new()
        );
        declaration.accounts = zones(&["example.com", "example.org"]);
        let guest = declaration.hosts.get_mut(&GUEST).expect("guest");
        guest.system = None;
        guest.records = [("example.org".parse().expect("a hostname"), Vec::new())].into();
        declaration.builder.host = LAPTOP;
        let site = declaration.components.get_mut(&SITE).expect("site");
        site.topics.clear();
        let expected = [
            "~ host guest: its image's system",
            "~ host guest: +records of example.org",
            "~ component site: -topic notes.note.v1",
            "+ account cloudflare example.org",
            "~ builder: laptop",
        ];
        assert_eq!(plain(&changes(&running, &declaration)), expected);
    }

    #[test]
    fn a_difference_that_has_no_words_of_its_own_has_a_line_all_the_same() {
        let key = |declaration: &mut Declaration| {
            let guest = declaration.hosts.get_mut(&GUEST).expect("guest");
            guest.key.push(0);
        };
        assert_eq!(shown(key), ["~ host guest"]);
    }
}
