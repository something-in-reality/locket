use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Debug};

use anyhow::Result;
use identity::{Root, Seed};
use manifest::{Definition, Files, Flake, Manifest, Printed, SecretFile};
use schema::Name;
use schema::declaration::{Component, Declaration, Host, Instance, Source};
use schema::nix::{NIX_DARWIN, NIXOS};

use crate::files::{self, Within};
use crate::line::{Line, Mark};
use crate::{Machine, Refusal};

#[derive(Debug)]
pub(crate) struct Evaluated {
    pub(crate) files: Files,
    printed: Printed,
    apps: BTreeMap<Name, Flake>,
    release: BTreeMap<Name, Definition>,
}

impl Evaluated {
    pub(crate) async fn read(machine: &Machine, within: Within<'_>) -> Result<Evaluated> {
        let directory = within.find(machine)?;
        let (nix, release) = (machine.nix(), machine.release.clone()?);
        let printed = nix.evaluate(&directory, release.format()).await;
        let Some(printed) = printed.map_err(Refusal::Nix)? else {
            return Err(Refusal::Another(directory.path).into());
        };
        let apps = printed.apps.iter();
        let apps = apps.map(|(name, input)| Ok((name.clone(), nix.app(name, input)?)));
        let apps = apps.collect::<Result<_, _>>().map_err(Refusal::Nix)?;
        Ok(Evaluated {
            files: files::read(&directory.path, printed.locket.clone())?,
            printed,
            apps,
            release: release.definitions()?,
        })
    }

    pub(crate) fn format(&self) -> u32 {
        self.printed.format
    }

    /// Returns the declaration that the files make after `before`, and the sealed files that no locket
    /// reads.
    pub(crate) fn declare(
        &self,
        root: Option<&Seed<Root>>,
        before: Option<&Declaration>,
    ) -> Result<(Declaration, Vec<SecretFile>), manifest::Error> {
        let manifest = Manifest::new(&self.files, &self.release, &self.printed, &self.apps);
        let declared = manifest.declare(root, before)?;
        Ok((declared.declaration, declared.unread))
    }
}

/// Returns each way in which `to` differs from `from`, a line each; first each component that
/// becomes `root` on its hosts, or no longer is.
pub(crate) fn changes(from: &Declaration, to: &Declaration) -> Vec<Line> {
    let mut lines = roots(from, to);
    let hosts = (&from.hosts, &to.hosts);
    lines.extend(compared("host", hosts, host));
    let [had, has] = [from, to].map(writers);
    let ended = had
        .into_iter()
        .filter(|(bucket, _)| !has.contains_key(bucket));
    lines.extend(ended.map(|((host, bucket), writer)| {
        let text = format!("access of `{writer}` to the bucket {bucket} of {host}");
        Line::change(Mark::Remove, text)
    }));
    let components = (&from.components, &to.components);
    lines.extend(compared("component", components, component));
    let none = BTreeMap::new();
    let providers: BTreeSet<&Name> = from.resources.keys().chain(to.resources.keys()).collect();
    for provider in providers {
        let [had, has] = [from, to].map(|it| it.resources.get(provider).unwrap_or(&none));
        lines.extend(compared(provider.as_str(), (had, has), |_, _| Vec::new()));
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
        let apps = components.filter(|(_, component)| component.built().is_some());
        let apps = apps.map(|(name, app)| (name, &app.hosts, &app.hostnames));
        let placed = [NIXOS, NIX_DARWIN].into_iter().filter_map(|name| {
            let sealed = it.components.get(&name)?.sealed.iter();
            Some(sealed.map(|(name, item)| (name, item.0.keys().collect::<Vec<_>>())))
        });
        let resources = it.resources.iter().flat_map(|(provider, places)| {
            let resources = places
                .iter()
                .flat_map(|(place, it)| it.iter().map(move |it| (place, it)));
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

/// Returns whose tokens open each bucket, by its host and its name.
fn writers(declaration: &Declaration) -> BTreeMap<(&Name, &String), &String> {
    let buckets = declaration.hosts.iter().flat_map(|(name, host)| {
        let buckets = host.buckets.iter();
        buckets.map(move |(bucket, it)| ((name, bucket), &it.writer.subject))
    });
    buckets.collect()
}

/// A component that is `root` can do anything that its hosts can.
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
    how.extend(entries("bucket", &from.buckets, &to.buckets));
    how.extend(entries("hostname", &from.serve, &to.serve));
    how
}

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
    use schema::declaration::{Bucket, Writer};
    use schema::interface::programs;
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
            [(Name::from_static("cloudflare"), zones.collect())].into()
        };
        let mut running = Declaration {
            resources: zones(&["example.com"]),
            ..Declaration::default()
        };
        let topic = "notes.note.v1".parse().expect("a topic");
        let site = running.components.get_mut(&SITE).expect("site");
        site.topics.insert(topic, Retention::Forever);
        let bucket = Bucket {
            provider: Name::from_static("google-cloud"),
            place: "acme".to_owned(),
            name: "acme-backup".to_owned(),
            writer: Writer {
                issuer: "https://relay.example.org".to_owned(),
                subject: "component:nixos@vm".to_owned(),
            },
        };
        let vm = running.hosts.get_mut(&VM).expect("vm");
        vm.buckets.insert("backup".to_owned(), bucket);
        let mut next = running.clone();
        next.serial += 1;
        assert_eq!(told(&running, &next), Vec::<String>::new());
        next.resources = zones(&["example.com", "example.org"]);
        let laptop = next.hosts.get_mut(&LAPTOP).expect("laptop");
        // It has no words of its own.
        laptop.key.push(0);
        let vm = next.hosts.get_mut(&VM).expect("vm");
        vm.system = None;
        vm.buckets.clear();
        next.builder.host = LAPTOP;
        let site = next.components.get_mut(&SITE).expect("site");
        site.topics.clear();
        site.instance.world.imports.push(programs::UNSAFE);
        let expected = [
            "+ component site: root",
            "~ host laptop",
            "~ host vm: its image's system",
            "~ host vm: -bucket backup",
            "- access of `component:nixos@vm` to the bucket backup of vm",
            "~ component site: -topic notes.note.v1",
            "+ cloudflare example.org",
            "~ builder: laptop",
        ];
        assert_eq!(told(&running, &next), expected);
        assert!(told(&next, &running).contains(&"- component site: root".to_owned()));
    }
}
