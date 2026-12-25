use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Debug};
use std::path::PathBuf;

use anyhow::Result;
use identity::{Root, Seed};
use manifest::{Files, Manifest, Printed, SecretFile, Versions};
use schema::Name;
use schema::declaration::{Component, Declaration, Host, Made, World};
use schema::nix::{NIX_DARWIN, NIXOS};

use crate::files::{self, Again, Opener, Stale, Within};
use crate::line::{Line, Mark};
use crate::{Machine, Refusal};

#[derive(Debug)]
pub(crate) struct Evaluated {
    directory: PathBuf,
    pub(crate) files: Files,
    printed: Printed,
}

impl Evaluated {
    pub(crate) async fn read(machine: &Machine, within: Within<'_>) -> Result<Evaluated> {
        let directory = within.find(machine)?;
        let printed = machine.nix().evaluate(&directory, machine.format?).await;
        let Some(printed) = printed.map_err(Refusal::Nix)? else {
            return Err(Refusal::Another(directory.path).into());
        };
        Ok(Evaluated {
            files: files::read(&directory.path, printed.locket.clone())?,
            printed,
            directory: directory.path,
        })
    }

    pub(crate) fn format(&self) -> u32 {
        self.printed.format
    }

    /// Returns what the modules of each host warn of.
    pub(crate) fn warnings(&self) -> impl Iterator<Item = (&Name, &str)> {
        let hosts = self.printed.hosts.iter();
        hosts.flat_map(|(name, host)| host.warnings.iter().map(move |it| (name, it.as_str())))
    }

    pub(crate) fn versions(&self) -> Versions {
        self.printed.versions()
    }

    /// Returns the declaration that the files make after `before`, and the sealed files that no locket
    /// reads.
    pub(crate) fn declare(
        &self,
        root: Option<&Seed<Root>>,
        before: Option<&Declaration>,
    ) -> Result<(Declaration, Vec<SecretFile>), manifest::Error> {
        let declared = self.manifest().declare(root, before)?;
        Ok((declared.declaration, declared.unread))
    }

    fn manifest(&self) -> Manifest<'_> {
        Manifest::new(&self.files, &self.printed)
    }

    /// Opens each sealed file that the locket reads, and seals those again that do not name the readers
    /// they are to have, which writes none of them. Returns these, and the declaration that the files then
    /// make in place of `declaration`.
    pub(crate) async fn seal(
        &mut self,
        machine: &Machine,
        root: Option<&Seed<Root>>,
        before: Option<&Declaration>,
        declaration: Declaration,
    ) -> Result<(Declaration, Stale)> {
        let readers = self.manifest().readers().map_err(Refusal::Manifest)?;
        let opener = Opener::new(machine, declaration.locket.clone())?;
        let recipients = files::recipients(&declaration)?;
        let mut stale = Stale {
            directory: self.directory.clone(),
            files: Vec::new(),
        };
        for (file, readers) in readers {
            let sealed = &self.files.sealed[&file];
            let value = opener.open(file.to_string(), sealed).await?;
            if *sealed.readers() == readers {
                continue;
            }
            let from = sealed.readers().clone();
            let sealed = recipients.seal(&value, &readers)?;
            self.files.sealed.insert(file.clone(), sealed.clone());
            stale.files.push(Again { file, from, sealed });
        }
        if stale.files.is_empty() {
            return Ok((declaration, stale));
        }
        let (declaration, _) = self.declare(root, before).map_err(Refusal::Manifest)?;
        Ok((declaration, stale))
    }
}

/// Returns each way in which `to` differs from `from`, a line each; first each component that
/// becomes `root` on its hosts, or opens sockets there, or no longer does, and the topics of each new one.
pub(crate) fn changes(from: &Declaration, to: &Declaration) -> Vec<Line> {
    let mut lines = reaching("root", World::is_root, (from, to));
    lines.extend(reaching("sockets", World::is_networked, (from, to)));
    lines.extend(topics(from, to));
    let hosts = (&from.hosts, &to.hosts);
    lines.extend(compared("host", hosts, host));
    let components = (&from.components, &to.components);
    lines.extend(compared("component", components, component));
    let none = Made::default();
    let providers: BTreeSet<&Name> = from.resources.keys().chain(to.resources.keys()).collect();
    for provider in providers {
        let [had, has] = [from, to].map(|it| it.resources.get(provider).unwrap_or(&none));
        let places = (&had.places, &has.places);
        lines.extend(compared(provider.as_str(), places, |_, _| Vec::new()));
    }
    let places = |it: &Declaration| {
        [
            ("database", Some(it.database.to_string())),
            ("storage", Some(it.storage.address.clone())),
            ("builder", Some(it.builder.host.to_string())),
            ("proxy", it.proxy.as_ref().map(Name::to_string)),
        ]
    };
    let places = places(from).into_iter().zip(places(to));
    let moved = places.filter(|(from, to)| from != to);
    lines.extend(moved.map(|(_, (what, to))| {
        let to = to.as_deref().unwrap_or("none");
        Line::change(Mark::Change, format!("{what}: {to}"))
    }));
    let is_folder = to.storage.address.starts_with("file://");
    if from.storage.address != to.storage.address || (is_folder && from.database != to.database) {
        let text =
            "the log begins empty, unless you copy `log` and `files` to its new storage first";
        lines.push(Line::warning(text));
    }
    let same = || {
        let serial = to.serial;
        let from = Declaration {
            serial,
            losing: to.losing.clone(),
            ..from.clone()
        };
        from == *to
    };
    if lines.is_empty() && !same() {
        lines.push(Line::change(Mark::Change, format!("locket {}", to.locket)));
    }
    lines
}

/// Returns the first thing in which `to` differs from `from` that no release of locket changes.
pub(crate) fn unlike(from: &Declaration, to: &Declaration) -> Option<&'static str> {
    let said = |it: &Declaration| {
        let hosts = it.hosts.iter().map(|(name, host)| (name, &host.users));
        let components = it.components.iter();
        let apps = components.filter(|(_, component)| !component.hostnames.is_empty());
        let apps = apps.map(|(name, app)| (name, &app.hosts, &app.hostnames));
        let placed = [NIXOS, NIX_DARWIN].into_iter().filter_map(|name| {
            let sealed = it.components.get(&name)?.sealed.iter();
            Some(sealed.map(|(name, item)| (name, item.0.keys().collect::<Vec<_>>())))
        });
        let resources = it.resources.iter().flat_map(|(provider, made)| {
            let resources =
                (made.places.iter()).flat_map(|(place, it)| it.iter().map(move |it| (place, it)));
            resources.map(move |(place, (name, settings))| {
                // A release has the images of its machines.
                let settings = (!name.starts_with("machine ")).then_some(settings);
                (provider, place, name, settings)
            })
        });
        [
            (
                "the hosts of the builder, the database or the proxy",
                shown((&it.builder.host, &it.database, &it.proxy)),
            ),
            ("the hosts or their users", shown(hosts.collect::<Vec<_>>())),
            ("the apps", shown(apps.collect::<Vec<_>>())),
            (
                "the resources of the providers",
                shown(resources.collect::<Vec<_>>()),
            ),
            ("the secrets", shown(placed.flatten().collect::<Vec<_>>())),
        ]
    };
    let both = said(from).into_iter().zip(said(to));
    let mut differs = both.filter(|(from, to)| from != to);
    differs.next().map(|((what, _), _)| what)
}

fn shown(value: impl Debug) -> String {
    format!("{value:?}")
}

/// Returns a line for each component whose world `reaches` out of it, to `what`, and did not, or no longer does.
fn reaching(
    what: &str,
    reaches: fn(&World) -> bool,
    (from, to): (&Declaration, &Declaration),
) -> Vec<Line> {
    let [old, new] = [from, to].map(|declaration| -> BTreeSet<&Name> {
        let components = declaration.components.iter();
        let reaching = components.filter(|(_, component)| reaches(&component.world));
        reaching.map(|(name, _)| name).collect()
    });
    let line = |mark, name| Line::change(mark, format!("component {name}: {what}"));
    let gained = new.difference(&old).map(|name| line(Mark::New, name));
    let lost = old.difference(&new).map(|name| line(Mark::Remove, name));
    gained.chain(lost).collect()
}

/// Returns a line for each component that `from` has not, with the topics that it reads and writes, if it has any.
fn topics(from: &Declaration, to: &Declaration) -> Vec<Line> {
    let new = to.components.iter();
    let new = new.filter(|(name, component)| {
        !from.components.contains_key(*name) && !component.topics.is_empty()
    });
    let lines = new.map(|(name, component)| {
        let topics: Vec<_> = component.topics.keys().map(ToString::to_string).collect();
        let topics = topics.join(", ");
        Line::change(Mark::New, format!("component {name}: topics {topics}"))
    });
    lines.collect()
}

/// `differs` says how two entries of one key differ.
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

fn host(from: &Host, to: &Host) -> Vec<String> {
    let mut how = Vec::new();
    let system = |host: &Host| host.system.as_ref().map(|system| system.path.clone());
    if system(from) != system(to) {
        how.push(match system(to) {
            Some(system) => format!("system {}", system.name()),
            None => "its image's system".to_owned(),
        });
    }
    how.extend(listed("user", &from.users, &to.users));
    how.extend(entries("hostname", &from.serve, &to.serve));
    how
}

fn component(from: &Component, to: &Component) -> Vec<String> {
    let mut how = listed("host", &from.hosts, &to.hosts);
    how.extend(listed("hostname", &from.hostnames, &to.hostnames));
    how.extend(entries("topic", &from.topics, &to.topics));
    how.extend(entries("secret", &from.sealed, &to.sealed));
    how.extend(listed("import", &from.world.imports, &to.world.imports));
    how.extend(listed("export", &from.world.exports, &to.world.exports));
    how
}

pub(crate) fn listed<T: Ord + fmt::Display>(
    what: &str,
    from: impl IntoIterator<Item = T>,
    to: impl IntoIterator<Item = T>,
) -> Vec<String> {
    let [from, to]: [BTreeSet<T>; 2] = [from.into_iter().collect(), to.into_iter().collect()];
    let new = to.difference(&from).map(|name| format!("+{what} {name}"));
    let gone = from.difference(&to).map(|name| format!("-{what} {name}"));
    new.chain(gone).collect()
}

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
    use schema::interface::{programs, sockets};
    use schema::test::{LAPTOP, SITE, VM};

    use super::*;

    fn told(from: &Declaration, to: &Declaration) -> Vec<String> {
        let lines = changes(from, to).into_iter().map(|line| line.to_string());
        let lines = lines.map(|line| anstream::adapter::strip_str(&line).to_string());
        lines.collect()
    }

    #[test]
    fn a_change_names_what_differs_of_each_part_and_nothing_else() {
        let zones = |zones: &[&str]| {
            let zones = zones.iter();
            let zones = zones.map(|zone| ((*zone).to_owned(), BTreeMap::new()));
            let made = Made {
                places: zones.collect(),
                ..Made::default()
            };
            [(Name::from_static("cloudflare"), made)].into()
        };
        let mut running = Declaration {
            resources: zones(&["example.com"]),
            ..Declaration::default()
        };
        let topic = "notes.note.v1".parse().expect("a topic");
        let site = running.components.get_mut(&SITE).expect("site");
        site.topics.insert(topic, Retention::Forever);
        let mut next = running.clone();
        next.serial += 1;
        assert_eq!(told(&running, &next), Vec::<String>::new());
        next.resources = zones(&["example.com", "example.org"]);
        let laptop = next.hosts.get_mut(&LAPTOP).expect("laptop");
        // It has no words of its own.
        laptop.recipient.push('0');
        let vm = next.hosts.get_mut(&VM).expect("vm");
        vm.system = None;
        next.builder.host = LAPTOP;
        let site = next.components.get_mut(&SITE).expect("site");
        site.topics.clear();
        site.world
            .imports
            .extend([programs::UNSAFE, sockets::TYPES]);
        let expected = [
            "+ component site: root",
            "+ component site: sockets",
            "~ host laptop",
            "~ host vm: its image's system",
            "~ component site: -topic notes.note.v1",
            "~ component site: +import locket:programs/unsafe@3.0.0",
            "~ component site: +import wasi:sockets/types@0.3.2",
            "+ cloudflare example.org",
            "~ builder: laptop",
        ];
        assert_eq!(told(&running, &next), expected);
        assert!(told(&next, &running).contains(&"- component site: root".to_owned()));
        next.components.remove(&SITE);
        let new = told(&next, &running);
        assert_eq!(new[0], "+ component site: topics notes.note.v1");
        assert!(new.contains(&"+ component site".to_owned()));
    }
}
