//! [`SystemConfiguration`]: what a system was composed from, as its toplevel links it in
//! `configuration.json`, and [`SystemConfiguration::changes`], what differs between two systems'.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nix::{Daemon, StorePath};
use protocol::persistence::Layout;
use protocol::process::{RekeyedSecret, SecretKind};
use provision::dns::Domain;
use serde::Deserialize;

use crate::error::{Error, Result};

/// The name of the file a system's toplevel links, which `lib.compose` writes into the store.
const FILE: &str = "configuration.json";

/// How many modules or managed files of one change a change lists by name: more are counted.
const LISTED: usize = 3;

/// The bytes of a gibibyte, the unit a guest's memory and disk are shown in.
const GIB: u64 = 1 << 30;

/// The input a system is composed with when it is a guest of the hypervisor or runs one.
const HYPERVISOR: &str = "hypervisor";

/// What a system was composed from: the host's configuration as `lib.compose` read it, each
/// input of the locket's flake by its short revision, locket by its version, and the store
/// path of each module and managed file by its path in the declaration; and on NixOS what it
/// mounts and keeps ([`Layout`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SystemConfiguration {
    configuration: Host,
    inputs: BTreeMap<String, String>,
    sources: BTreeMap<String, String>,
    #[serde(flatten)]
    layout: Layout,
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
    /// Each secret the host's services read, with its kind.
    #[serde(default)]
    secrets: BTreeMap<String, SecretKind>,
    /// Each Resend domain the host sends from, with the key it is managed with.
    #[serde(default)]
    resend: BTreeMap<Domain, Sender>,
}

/// A Resend domain a host sends from: the key it is managed with, rekeyed for the host; none
/// where the host may read no such secret.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Sender {
    key: Option<RekeyedSecret>,
}

/// A managed file: its owner, its path below the owner's home, and its source, when it links
/// to a store copy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct File {
    owner: String,
    path: String,
    source: Option<String>,
}

/// A guest of a darwin host: its name, its memory and disk in bytes, and its devices, which its
/// own system states, its displays and whether it has sound, none in a system composed before a
/// guest had them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Guest {
    name: String,
    memory: u64,
    disk: u64,
    #[serde(default)]
    displays: u32,
    #[serde(default)]
    sound: bool,
}

impl SystemConfiguration {
    /// Returns the configuration the system `derivation` builds links, read from the
    /// derivation's references in the store `daemon` serves; `None` when the store holds no such
    /// derivation or it references no configuration.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the store fails to answer, [`Error::Io`] when the configuration fails
    /// to read, and [`Error::Configuration`] when it fails to parse.
    pub async fn of_derivation(
        derivation: &StorePath,
        daemon: &mut Daemon,
    ) -> Result<Option<SystemConfiguration>> {
        let Some(info) = daemon.query_path_info(derivation).await? else {
            return Ok(None);
        };
        let suffix = format!("-{FILE}");
        let file = info
            .references
            .iter()
            .find(|reference| reference.to_string().ends_with(&suffix));
        let Some(file) = file else {
            return Ok(None);
        };
        let path = PathBuf::from(file.to_string());
        let text = fs_err::read_to_string(&path)?;
        let configuration =
            serde_json::from_str(&text).map_err(|source| Error::Configuration { path, source })?;
        Ok(Some(configuration))
    }

    /// Returns each Resend domain the system sends from, with the key it is managed with, rekeyed
    /// for its host.
    #[must_use]
    pub fn resend(&self) -> BTreeMap<Domain, RekeyedSecret> {
        let senders = self.configuration.resend.iter();
        senders
            .filter_map(|(domain, sender)| Some((domain.clone(), sender.key.clone()?)))
            .collect()
    }

    /// Returns whether the host reaches the system of `to` from that of `self` only by a reboot
    /// ([`Layout::reboots`]), which its switch then performs.
    #[must_use]
    pub fn reboots(&self, to: &SystemConfiguration) -> bool {
        self.layout.reboots(&to.layout)
    }

    /// Returns what differs from `self` to `to`, each as a few words: first `reboots: mounts
    /// change` where the host reboots into `to` ([`SystemConfiguration::reboots`]), and each path
    /// it keeps added or removed, `kept /var/lib/stalwart added`; each input that moved,
    /// `nixpkgs e713fda → 1b2c3d4`; the modules added, changed, moved and removed, a module
    /// removed under one path and added under another with the same source in the store being
    /// moved, `module modules/zsh → modules/shell/zsh`; each user added or removed; the managed
    /// files added, changed and removed; modules and files each by name up to [`LISTED`] of one
    /// change and counted past it; each secret of the host's services added with its source,
    /// `secret admin-password added`, removed or changed; each guest
    /// added or removed, each guest's memory and disk, `dev memory 12 → 14 GiB`, its displays and
    /// sound, which the hypervisor changes at the guest's restart, `dev displays 0 → 1 at
    /// restart`, `dev sound off → on at restart`, with [`unsaved`]'s note for a guest added or
    /// changed that gains a display; and each guest that
    /// restarts: one whose host comes to run its guests under the hypervisor, the input `to`
    /// holds and `self` does not.
    #[must_use]
    pub fn changes(&self, to: &SystemConfiguration) -> Vec<String> {
        let (old, new) = (&self.configuration, &to.configuration);
        let mut changes = Vec::new();
        if self.reboots(to) {
            changes.push(String::from("reboots: mounts change"));
        }
        let kept = |layout: &Layout| -> BTreeMap<String, ()> {
            let kept = layout
                .persistence
                .iter()
                .flat_map(|persistence| &persistence.kept);
            kept.map(|path| (path.display().to_string(), ())).collect()
        };
        let kept = (kept(&self.layout), kept(&to.layout));
        changes.extend(set("kept", paired(&kept.0, &kept.1)));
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
        changes.extend(counted("module", moved(paired(&modules.0, &modules.1))));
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
        let files = paired(&files.0, &files.1).filter_map(|(name, values)| {
            let change = change(values)?;
            Some((change, format!("{name} {change}")))
        });
        changes.extend(counted("file", files));
        for (secret, sources) in paired(&old.secrets, &new.secrets) {
            match sources {
                (None, Some(_)) => changes.push(format!("secret {secret} added")),
                (Some(_), None) => changes.push(format!("secret {secret} removed")),
                (Some(before), Some(after)) if before != after => {
                    changes.push(format!("secret {secret} changed"));
                }
                _ => {}
            }
        }
        let guests = |host: &Host| -> BTreeMap<String, Guest> {
            let guests = host.guests.iter();
            guests
                .map(|guest| (guest.name.clone(), guest.clone()))
                .collect()
        };
        let guests = (guests(old), guests(new));
        let moved = !self.inputs.contains_key(HYPERVISOR) && to.inputs.contains_key(HYPERVISOR);
        for (guest, held) in paired(&guests.0, &guests.1) {
            match held {
                (Some(from), Some(to)) => {
                    let sizes = [
                        ("memory", from.memory, to.memory),
                        ("disk", from.disk, to.disk),
                    ];
                    changes.extend(sizes.into_iter().filter(|(_, from, to)| from != to).map(
                        |(setting, from, to)| {
                            format!("{guest} {setting} {} → {} GiB", gib(from), gib(to))
                        },
                    ));
                    if from.displays != to.displays {
                        let (from, to) = (from.displays, to.displays);
                        changes.push(format!("{guest} displays {from} → {to} at restart"));
                    }
                    if from.sound != to.sound {
                        let (from, to) = (switched(from.sound), switched(to.sound));
                        changes.push(format!("{guest} sound {from} → {to} at restart"));
                    }
                    if moved {
                        changes.push(format!("guest {guest} restarts"));
                    }
                }
                (None, Some(_)) => {
                    changes.push(format!("guest {guest} added"));
                }
                (Some(_), None) => changes.push(format!("guest {guest} removed")),
                (None, None) => {}
            }
        }
        changes
    }
}

/// Returns a device's state as a change names it: `on` or `off`.
fn switched(on: bool) -> &'static str {
    if on { "on" } else { "off" }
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

/// Returns each of `paired`'s `kind` added, changed or removed, as `user guest added`.
fn set<'a, V: PartialEq + 'a>(
    kind: &'a str,
    paired: impl Iterator<Item = (&'a String, (Option<&'a V>, Option<&'a V>))> + 'a,
) -> impl Iterator<Item = String> + 'a {
    paired.filter_map(move |(name, values)| {
        let change = change(values)?;
        Some(format!("{kind} {name} {change}"))
    })
}

/// The source of a module in the store, when the system's configuration names one.
type Source = Option<String>;

/// Returns each of `paired`'s modules that differs, as `(change, words)`: a module removed whose
/// source is that of a module added is moved, `modules/zsh → modules/shell/zsh`, and any other is
/// its name and its change, `modules/zsh changed`.
fn moved<'a>(
    paired: impl Iterator<Item = (&'a String, (Option<&'a Source>, Option<&'a Source>))>,
) -> Vec<(&'static str, String)> {
    let mut changes = Vec::new();
    let mut added: Vec<(&String, &String)> = Vec::new();
    let mut removed = Vec::new();
    for (name, values) in paired {
        match values {
            (None, Some(Some(source))) => added.push((name, source)),
            (Some(Some(source)), None) => removed.push((name, source)),
            values => {
                changes.extend(change(values).map(|change| (change, format!("{name} {change}"))))
            }
        }
    }
    for (name, source) in removed {
        match added.iter().position(|(_, to)| *to == source) {
            Some(index) => {
                let (to, _) = added.remove(index);
                changes.push(("moved", format!("{name} → {to}")));
            }
            None => changes.push(("removed", format!("{name} removed"))),
        }
    }
    changes.extend(
        added
            .into_iter()
            .map(|(name, _)| ("added", format!("{name} added"))),
    );
    changes
}

/// Returns `changes` of `kind`, each `(change, words)`, in the order added, changed, moved,
/// removed: by its words, as `file ~dyl/.zshrc changed`, while one change lists at most
/// [`LISTED`], and else counted, as `4 files changed`.
fn counted(kind: &str, changes: impl IntoIterator<Item = (&'static str, String)>) -> Vec<String> {
    let mut listed: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (change, words) in changes {
        listed.entry(change).or_default().push(words);
    }
    ["added", "changed", "moved", "removed"]
        .into_iter()
        .filter_map(|change| Some((change, listed.remove(change)?)))
        .flat_map(|(change, words)| match words.len() {
            count if count > LISTED => vec![format!("{count} {kind}s {change}")],
            _ => words
                .into_iter()
                .map(|words| format!("{kind} {words}"))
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

    // A system's Resend domains read with each key, rekeyed for its host, as compose links it; a
    // domain whose key the host may not read is left out.
    #[test]
    fn resend_domains_are_read_with_their_keys() {
        let system = configuration(json!({
            "configuration": { "resend": {
                "example.com": { "key": {
                    "sealed": "AB2txKMEL4vCCaUFwAXxsfk0txjqEaeAF5f74W//Mw==",
                    "associated-data": ["modules/mail/stalwart/secrets/resend-key.secret", "resend-key"],
                } },
                "other.com": { "key": null },
            } },
            "inputs": {},
            "sources": {},
        }));
        let resend = system.resend();
        let domains: Vec<&str> = resend.keys().map(|domain| domain.as_str()).collect();
        assert_eq!(domains, ["example.com"]);
        assert_eq!(
            resend
                .values()
                .next()
                .map(|key| key.associated_data[1].as_str()),
            Some("resend-key")
        );
    }

    // Each input that moved, module added, changed, moved to another path with its source or
    // removed, user added or removed, managed file added, changed or removed, counted past three,
    // and guest setting that changed is named; what is equal is not.
    #[test]
    fn changes_name_what_differs() {
        let old = configuration(json!({
            "configuration": {
                "modules": ["hosts/default", "modules/zsh", "modules/old", "modules/git"],
                "users": ["dyl"],
                "files": [
                    { "owner": "dyl", "path": ".zshrc", "source": "modules/zsh/home/.zshrc" },
                    { "owner": "dyl", "path": "a", "source": "a" },
                ],
                "guests": [{ "name": "dev", "memory": 12 * GIB, "disk": 64 * GIB, "image": "x" }],
                "secrets": { "relay-key": "sealed", "api-token": "sealed" },
                "class": "darwin",
            },
            "inputs": { "locket": "0.63.0", "nixpkgs": "e713fda", "nix-darwin": "1111111" },
            "sources": {
                "hosts/default": "/nix/store/a", "modules/zsh": "/nix/store/b",
                "modules/zsh/home/.zshrc": "/nix/store/c", "a": "/nix/store/d",
                "modules/git": "/nix/store/g",
            },
        }));
        let new = configuration(json!({
            "configuration": {
                "modules": ["hosts/default", "modules/zsh", "modules/new", "modules/tools/git"],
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
                "secrets": { "relay-key": "derived", "admin-password": "derived" },
            },
            "inputs": { "locket": "0.64.0", "nixpkgs": "e713fda", "nix-darwin": "2222222" },
            "sources": {
                "hosts/default": "/nix/store/a", "modules/zsh": "/nix/store/e",
                "modules/zsh/home/.zshrc": "/nix/store/f", "a": "/nix/store/d",
                "modules/tools/git": "/nix/store/g",
            },
        }));
        assert_eq!(
            old.changes(&new),
            [
                "locket 0.63.0 → 0.64.0",
                "nix-darwin 1111111 → 2222222",
                "module modules/new added",
                "module modules/zsh changed",
                "module modules/git → modules/tools/git",
                "module modules/old removed",
                "user guest added",
                "4 files added",
                "file ~dyl/.zshrc changed",
                "secret admin-password added",
                "secret api-token removed",
                "secret relay-key changed",
                "dev memory 12 → 14 GiB",
                "dev disk 64 → 200 GiB",
            ]
        );
        assert!(new.changes(&new).is_empty());
        assert_eq!(gib(GIB * 3 / 2), "1.5");
    }

    // A system that drops or changes a mount reboots, said first, and each path it keeps added
    // or removed is named; one that adds a mount alone, or a system before mounts were stated,
    // does not reboot.
    #[test]
    fn a_dropped_mount_reboots_and_kept_paths_are_named() {
        let system = |mounts: serde_json::Value, kept: &[&str]| {
            let persistence = (!kept.is_empty()).then(|| json!({ "root": "/pool", "kept": kept }));
            configuration(json!({
                "configuration": {}, "inputs": {}, "sources": {},
                "mounts": mounts, "persistence": persistence,
            }))
        };
        let bind = |what: &str| json!({ "what": what, "type": "none", "options": "bind" });
        let binds = system(
            json!({ "/nix": bind("/pool/nix"), "/var": bind("/pool/var") }),
            &[],
        );
        let kept = system(
            json!({ "/nix": bind("/pool/nix"), "/var/lib/nixos": bind("/pool/var/lib/nixos") }),
            &["/var/lib/nixos", "/var/lib/stalwart"],
        );
        let fewer = system(
            json!({ "/nix": bind("/pool/nix"), "/var/lib/nixos": bind("/pool/var/lib/nixos") }),
            &["/var/lib/nixos", "/var/log"],
        );
        assert!(binds.reboots(&kept));
        assert_eq!(
            binds.changes(&kept),
            [
                "reboots: mounts change",
                "kept /var/lib/nixos added",
                "kept /var/lib/stalwart added",
            ]
        );
        assert!(!kept.reboots(&fewer));
        assert_eq!(
            kept.changes(&fewer),
            ["kept /var/lib/stalwart removed", "kept /var/log added"]
        );
        let earlier = configuration(json!({ "configuration": {}, "inputs": {}, "sources": {} }));
        assert!(!earlier.reboots(&kept));
        assert!(!kept.reboots(&earlier));
    }

    // Forty modules moved from one directory to another, each with its source, are one counted
    // line.
    #[test]
    fn modules_moved_together_are_counted() {
        let system = |directory: &str| {
            let modules: Vec<String> = (0..40)
                .map(|index| format!("{directory}/{index}"))
                .collect();
            let sources: serde_json::Map<String, serde_json::Value> = modules
                .iter()
                .enumerate()
                .map(|(index, module)| (module.clone(), json!(format!("/nix/store/{index}"))))
                .collect();
            configuration(json!({
                "configuration": { "modules": modules },
                "inputs": {},
                "sources": sources,
            }))
        };
        assert_eq!(
            system("modules/shell").changes(&system("modules/tools")),
            ["40 modules moved"]
        );
    }

    // A guest's displays and sound change at its restart; a guest that gains a display, changed
    // or added, is powered off at stop instead of saved, and one that loses them or keeps one is
    // not. A system composed before guests had devices reads as headless and silent.
    #[test]
    fn devices_change_at_restart_and_a_display_powers_off_at_stop() {
        let system = |guests: serde_json::Value| {
            configuration(json!({
                "configuration": { "guests": guests },
                "inputs": {},
                "sources": {},
            }))
        };
        let guest = |name: &str, displays: u32| json!({ "name": name, "memory": 12 * GIB, "disk": 64 * GIB, "displays": displays });
        let earlier = system(json!([{ "name": "dev", "memory": 12 * GIB, "disk": 64 * GIB }]));
        let headless = system(json!([guest("dev", 0)]));
        let one = system(json!([guest("dev", 1)]));
        let two = system(json!([guest("dev", 2), guest("work", 1)]));
        assert!(earlier.changes(&headless).is_empty());
        assert_eq!(headless.changes(&one), ["dev displays 0 → 1 at restart"]);
        assert_eq!(
            one.changes(&two),
            ["dev displays 1 → 2 at restart", "guest work added",]
        );
        assert_eq!(
            two.changes(&headless),
            ["dev displays 2 → 0 at restart", "guest work removed"]
        );
        let sound = |sound: bool| {
            system(json!([{ "name": "dev", "memory": 12 * GIB, "disk": 64 * GIB, "sound": sound }]))
        };
        assert!(earlier.changes(&sound(false)).is_empty());
        assert_eq!(
            sound(false).changes(&sound(true)),
            ["dev sound off → on at restart"]
        );
        assert_eq!(
            sound(true).changes(&earlier),
            ["dev sound on → off at restart"]
        );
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
        let released = system(json!({ "locket": "0.67.0" }));
        let first = system(json!({ "locket": "0.68.0", "hypervisor": "1ac171c" }));
        let second = system(json!({ "locket": "0.68.0", "hypervisor": "2bd282d" }));
        assert_eq!(
            released.changes(&first),
            [
                "input hypervisor added",
                "locket 0.67.0 → 0.68.0",
                "guest dev restarts",
            ]
        );
        assert_eq!(first.changes(&second), ["hypervisor 1ac171c → 2bd282d"]);
    }
}
