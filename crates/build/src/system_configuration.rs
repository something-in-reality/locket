//! [`SystemConfiguration`]: what a system was composed from, as its toplevel links it in
//! `configuration.json`, and [`SystemConfiguration::changes`], what differs between two systems'.

use std::collections::{BTreeMap, BTreeSet};

use nix::{Daemon, StorePath};
use serde::Deserialize;

/// The name of the file a system's toplevel links, which `lib.compose` writes into the store.
const FILE: &str = "configuration.json";

/// How many of one kind of managed file's changes a change lists by name: more are counted.
const LISTED: usize = 3;

/// The bytes of a gibibyte, the unit a guest's memory and disk are shown in.
const GIB: u64 = 1 << 30;

/// The input a system is composed with when it is a guest of the hypervisor or runs one.
const HYPERVISOR: &str = "hypervisor";

/// What a system was composed from: the host's configuration as `lib.compose` read it, each
/// input of the cluster's flake by its short revision, belmont by its version, and the store
/// path of each module and managed file by its path in the declaration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SystemConfiguration {
    configuration: Host,
    inputs: BTreeMap<String, String>,
    sources: BTreeMap<String, String>,
}

/// The parts of a host's configuration a change names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct Host {
    #[serde(default)]
    modules: Vec<String>,
    #[serde(default)]
    users: Vec<String>,
    #[serde(default)]
    files: Vec<File>,
    #[serde(default)]
    guests: Vec<Guest>,
}

/// A managed file: its owner, its path below the owner's home, and its source, when it links
/// to a store copy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct File {
    owner: String,
    path: String,
    source: Option<String>,
}

/// A guest of a darwin host: its name, and its memory and disk in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Guest {
    name: String,
    memory: u64,
    disk: u64,
}

impl SystemConfiguration {
    /// Returns the configuration the system `derivation` builds links, read from the
    /// derivation's references in the store `daemon` serves; `None` when the store holds no such
    /// derivation or it references no configuration.
    pub async fn of_derivation(
        derivation: &StorePath,
        daemon: &mut Daemon,
    ) -> Option<SystemConfiguration> {
        let info = daemon.query_path_info(derivation).await.ok()??;
        let suffix = format!("-{FILE}");
        let file = info
            .references
            .iter()
            .find(|reference| reference.to_string().ends_with(&suffix))?;
        let text = fs_err::read_to_string(file.to_string()).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Returns what differs from `self` to `to`, each as a few words: each input that moved,
    /// `nixpkgs e713fda → 1b2c3d4`; each module and user added or removed, and each module whose
    /// source changed; the managed files added, changed and removed, each by name up to three
    /// and counted past them; each guest added or removed, each guest's memory and disk,
    /// `dev memory 12 → 14 GiB`, and each guest that restarts: one whose host comes to run its
    /// guests under the hypervisor, the input `to` holds and `self` does not.
    #[must_use]
    pub fn changes(&self, to: &SystemConfiguration) -> Vec<String> {
        let (old, new) = (&self.configuration, &to.configuration);
        let mut changes = Vec::new();
        for (input, (before, after)) in paired(&self.inputs, &to.inputs) {
            match (before, after) {
                (Some(before), Some(after)) if before != after => {
                    changes.push(format!("{input} {before} → {after}"));
                }
                (None, Some(_)) => changes.push(format!("input {input} added")),
                (Some(_), None) => changes.push(format!("input {input} removed")),
                _ => {}
            }
        }
        let sourced = |modules: &[String], sources: &BTreeMap<String, String>| {
            modules
                .iter()
                .map(|module| (module.clone(), sources.get(module).cloned()))
                .collect::<BTreeMap<_, _>>()
        };
        let modules = (
            sourced(&old.modules, &self.sources),
            sourced(&new.modules, &to.sources),
        );
        changes.extend(set("module", paired(&modules.0, &modules.1)));
        let users = |users: &[String]| -> BTreeMap<String, ()> {
            users.iter().map(|user| (user.clone(), ())).collect()
        };
        let users = (users(&old.users), users(&new.users));
        changes.extend(set("user", paired(&users.0, &users.1)));
        let files = |host: &Host, sources: &BTreeMap<String, String>| {
            host.files
                .iter()
                .map(|file| {
                    let source = file.source.as_ref().and_then(|source| sources.get(source));
                    (format!("~{}/{}", file.owner, file.path), source.cloned())
                })
                .collect::<BTreeMap<_, _>>()
        };
        let files = (files(old, &self.sources), files(new, &to.sources));
        changes.extend(counted("file", paired(&files.0, &files.1)));
        let guests = |host: &Host| -> BTreeMap<String, (u64, u64)> {
            let guests = host.guests.iter();
            guests
                .map(|guest| (guest.name.clone(), (guest.memory, guest.disk)))
                .collect()
        };
        let guests = (guests(old), guests(new));
        let moved = !self.inputs.contains_key(HYPERVISOR) && to.inputs.contains_key(HYPERVISOR);
        for (guest, sizes) in paired(&guests.0, &guests.1) {
            match sizes {
                (Some((memory, disk)), Some((to_memory, to_disk))) => {
                    let sizes = [("memory", memory, to_memory), ("disk", disk, to_disk)];
                    changes.extend(sizes.into_iter().filter(|(_, from, to)| from != to).map(
                        |(setting, from, to)| {
                            format!("{guest} {setting} {} → {} GiB", gib(*from), gib(*to))
                        },
                    ));
                    if moved {
                        changes.push(format!("restarts guest {guest} under the hypervisor"));
                    }
                }
                (None, Some(_)) => changes.push(format!("guest {guest} added")),
                (Some(_), None) => changes.push(format!("guest {guest} removed")),
                (None, None) => {}
            }
        }
        changes
    }
}

/// Returns each key of `old` or `new` with its value in each, in the keys' order.
fn paired<'a, K: Ord, V>(
    old: &'a BTreeMap<K, V>,
    new: &'a BTreeMap<K, V>,
) -> impl Iterator<Item = (&'a K, (Option<&'a V>, Option<&'a V>))> {
    let keys: BTreeSet<&K> = old.keys().chain(new.keys()).collect();
    keys.into_iter()
        .map(|key| (key, (old.get(key), new.get(key))))
}

/// Returns each of `paired`'s `kind` added, changed or removed, as `module users/dyl added`.
fn set<'a, V: PartialEq + 'a>(
    kind: &'a str,
    paired: impl Iterator<Item = (&'a String, (Option<&'a V>, Option<&'a V>))> + 'a,
) -> impl Iterator<Item = String> + 'a {
    paired.filter_map(move |(name, values)| {
        let change = change(values)?;
        Some(format!("{kind} {name} {change}"))
    })
}

/// Returns each of `paired`'s `kind` added, changed and removed: by name, as
/// `file ~dyl/.zshrc changed`, while one change lists at most [`LISTED`], and else counted, as
/// `4 files changed`.
fn counted<'a, V: PartialEq + 'a>(
    kind: &str,
    paired: impl Iterator<Item = (&'a String, (Option<&'a V>, Option<&'a V>))>,
) -> Vec<String> {
    let mut changed: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
    for (name, values) in paired {
        if let Some(change) = change(values) {
            changed.entry(change).or_default().push(name);
        }
    }
    ["added", "changed", "removed"]
        .into_iter()
        .filter_map(|change| Some((change, changed.remove(change)?)))
        .flat_map(|(change, names)| match names.len() {
            count if count > LISTED => vec![format!("{count} {kind}s {change}")],
            _ => names
                .into_iter()
                .map(|name| format!("{kind} {name} {change}"))
                .collect(),
        })
        .collect()
}

/// Returns how a value differs between two configurations: `added`, `changed` or `removed`.
fn change<V: PartialEq>(values: (Option<&V>, Option<&V>)) -> Option<&'static str> {
    match values {
        (None, Some(_)) => Some("added"),
        (Some(_), None) => Some("removed"),
        (Some(old), Some(new)) if old != new => Some("changed"),
        _ => None,
    }
}

/// Returns `bytes` in gibibytes: whole when it is, else to one decimal.
fn gib(bytes: u64) -> String {
    if bytes.is_multiple_of(GIB) {
        (bytes / GIB).to_string()
    } else {
        #[expect(clippy::cast_precision_loss, reason = "one decimal is shown")]
        let gib = bytes as f64 / GIB as f64;
        format!("{gib:.1}")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn configuration(value: serde_json::Value) -> SystemConfiguration {
        serde_json::from_value(value).expect("a configuration")
    }

    // Each input that moved, module and user added or removed, module whose source changed,
    // managed file added, changed or removed, counted past three, and guest setting that changed
    // is named; what is equal is not.
    #[test]
    fn changes_name_what_differs() {
        let old = configuration(json!({
            "configuration": {
                "modules": ["hosts/default", "modules/zsh", "modules/old"],
                "users": ["dyl"],
                "files": [
                    { "owner": "dyl", "path": ".zshrc", "source": "modules/zsh/home/.zshrc" },
                    { "owner": "dyl", "path": "a", "source": "a" },
                ],
                "guests": [{ "name": "dev", "memory": 12 * GIB, "disk": 64 * GIB, "image": "x" }],
                "class": "darwin",
            },
            "inputs": { "belmont": "0.63.0", "nixpkgs": "e713fda", "nix-darwin": "1111111" },
            "sources": {
                "hosts/default": "/nix/store/a", "modules/zsh": "/nix/store/b",
                "modules/zsh/home/.zshrc": "/nix/store/c", "a": "/nix/store/d",
            },
        }));
        let new = configuration(json!({
            "configuration": {
                "modules": ["hosts/default", "modules/zsh", "modules/new"],
                "users": ["dyl", "guest"],
                "files": [
                    { "owner": "dyl", "path": ".zshrc", "source": "modules/zsh/home/.zshrc" },
                    { "owner": "dyl", "path": "a", "source": "a" },
                    { "owner": "dyl", "path": "b", "source": "b" },
                    { "owner": "dyl", "path": "c", "source": "c" },
                    { "owner": "dyl", "path": "d", "source": "d" },
                    { "owner": "dyl", "path": "e", "source": "e" },
                ],
                "guests": [{ "name": "dev", "memory": 14 * GIB, "disk": 200 * GIB, "image": "x" }],
            },
            "inputs": { "belmont": "0.64.0", "nixpkgs": "e713fda", "nix-darwin": "2222222" },
            "sources": {
                "hosts/default": "/nix/store/a", "modules/zsh": "/nix/store/e",
                "modules/zsh/home/.zshrc": "/nix/store/f", "a": "/nix/store/d",
            },
        }));
        assert_eq!(
            old.changes(&new),
            [
                "belmont 0.63.0 → 0.64.0",
                "nix-darwin 1111111 → 2222222",
                "module modules/new added",
                "module modules/old removed",
                "module modules/zsh changed",
                "user guest added",
                "4 files added",
                "file ~dyl/.zshrc changed",
                "dev memory 12 → 14 GiB",
                "dev disk 64 → 200 GiB",
            ]
        );
        assert!(new.changes(&new).is_empty());
        assert_eq!(gib(GIB * 3 / 2), "1.5");
    }

    // A host whose system gains the hypervisor as an input restarts each guest it keeps; a
    // later move of the input restarts none.
    #[test]
    fn guest_restarts_when_its_host_comes_to_run_it_under_the_hypervisor() {
        let system = |inputs: serde_json::Value| {
            configuration(json!({
                "configuration": {
                    "guests": [{ "name": "dev", "memory": 12 * GIB, "disk": 64 * GIB }],
                },
                "inputs": inputs,
                "sources": {},
            }))
        };
        let vfkit = system(json!({ "belmont": "0.67.0" }));
        let first = system(json!({ "belmont": "0.68.0", "hypervisor": "1ac171c" }));
        let second = system(json!({ "belmont": "0.68.0", "hypervisor": "2bd282d" }));
        assert_eq!(
            vfkit.changes(&first),
            [
                "belmont 0.67.0 → 0.68.0",
                "input hypervisor added",
                "restarts guest dev under the hypervisor",
            ]
        );
        assert_eq!(first.changes(&second), ["hypervisor 1ac171c → 2bd282d"]);
    }
}
