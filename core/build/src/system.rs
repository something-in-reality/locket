//! [`System`]: what a host's system states to the rest of the locket, its `configuration.json`,
//! and [`System::changes`], what differs between two systems'.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use control::Grant;
use declaration::File;
use identity::{Name, UserName};
use nix::{Daemon, StorePath};
use provider::Requirements;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The name of the file a system's toplevel links.
const FILE: &str = "configuration.json";

/// How many parts or managed files of one change a change lists by name: more are counted.
const LISTED: usize = 3;

/// What a host's system states to the rest of the locket: `configuration.json`, linked from its
/// toplevel, which evaluation writes (`system.build.configuration`).
///
/// # Examples
///
/// ```
/// use build::System;
///
/// let system: System = serde_json::from_str(r#"{
///     "units": { "web": { "service": "web", "append": ["web"], "read": [], "serves": ["locket/http/1"] } },
///     "requirements": { "names": ["www.example.com"] }
/// }"#)?;
/// assert_eq!(system.units["web"].grant.append[0].to_string(), "web");
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct System {
    /// The host's units, by name.
    pub units: BTreeMap<Name, Unit>,
    /// What the host requires of the world.
    pub requirements: Requirements,
    /// The declaration-relative paths of the parts it was composed from, in import order.
    #[serde(default)]
    pub modules: Vec<String>,
    /// The users it carries.
    #[serde(default)]
    pub users: Vec<UserName>,
    /// The files it manages in its users' homes.
    #[serde(default)]
    pub files: Vec<File>,
    /// Each secret its services read, with its kind.
    #[serde(default)]
    pub secrets: BTreeMap<String, SecretKind>,
    /// The names of the secrets its users read, `locket.secrets`.
    #[serde(
        default,
        rename = "user-secrets",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub user_secrets: BTreeSet<String>,
    /// Each input of the locket's flake by its short revision.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    /// The store path of each part and managed file, by its path in the declaration.
    #[serde(default)]
    pub sources: BTreeMap<String, String>,
    /// On NixOS, what the system boots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<Boot>,
    /// On NixOS, each filesystem of its fstab by its mount point.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mounts: BTreeMap<String, Mount>,
    /// On NixOS, the persistent root and every path the host keeps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistence: Option<Persistence>,
}

/// A unit as its host's system states it: the systemd service it is, and its grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    /// The systemd service, which takes the unit's credential as `locket`.
    pub service: String,
    /// What the unit may do in the locket.
    #[serde(flatten)]
    pub grant: Grant,
}

/// What a NixOS system boots: the kernel's image, the initrd, and the kernel's command line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Boot {
    /// The kernel's image.
    pub kernel: String,
    /// The initrd.
    pub initrd: String,
    /// The kernel's command line, its parameters joined by spaces.
    pub params: String,
}

/// A filesystem of a NixOS host's fstab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    /// Its device.
    pub what: String,
    /// Its type.
    #[serde(rename = "type")]
    pub kind: String,
    /// Its options, joined by `,`.
    pub options: String,
}

/// What a NixOS host keeps across boots of its tmpfs root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Persistence {
    /// The persistent root, which holds each kept path at the same path below it.
    pub root: String,
    /// Every path the host keeps, absolute.
    pub kept: Vec<String>,
}

/// The kind of a secret a service reads, as `systemd.services.<service>.secrets.<name>` states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretKind {
    /// Sealed under the key in a part's own `secrets/`.
    Sealed,
    /// Derived from the host's seed by its name.
    Derived,
    /// An Ed25519 signing key derived from the host's seed.
    Ed25519,
    /// A P-256 signing key derived from the host's seed.
    P256,
    /// A token signed with the P-256 key derived from the host's seed by the secret's name.
    Token,
}

impl Persistence {
    /// Returns whether `path`, absolute, is kept, or holds a kept path, so a check leaves it.
    #[must_use]
    pub fn keeps(&self, path: &Path) -> bool {
        (self.kept.iter()).any(|kept| Path::new(kept).starts_with(path) || path.starts_with(kept))
    }

    /// Returns each of `entries`, absolute, that no kept path is or holds, in order.
    #[must_use]
    pub fn unkept(&self, entries: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
        let mut unkept: Vec<PathBuf> = (entries.into_iter())
            .filter(|entry| !self.keeps(entry))
            .collect();
        unkept.sort();
        unkept
    }
}

impl System {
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
    ) -> Result<Option<Self>> {
        let Some(info) = daemon.query_path_info(derivation).await? else {
            return Ok(None);
        };
        let suffix = format!("-{FILE}");
        let file =
            (info.references.iter()).find(|reference| reference.to_string().ends_with(&suffix));
        let Some(file) = file else {
            return Ok(None);
        };
        let path = PathBuf::from(file.to_string());
        let text = fs_err::read_to_string(&path)?;
        let system =
            serde_json::from_str(&text).map_err(|source| Error::Configuration { path, source })?;
        Ok(Some(system))
    }

    /// Returns whether the host reaches `to` from `self` only by a reboot: `to` boots another
    /// kernel, initrd or command line, or drops or changes a filesystem of `self`. A system that
    /// states no boot or no mounts changes none of it.
    #[must_use]
    pub fn reboots(&self, to: &System) -> bool {
        self.boots(to) || self.remounts(to)
    }

    /// Returns whether `to` states a boot other than `self`'s.
    fn boots(&self, to: &System) -> bool {
        to.boot.is_some() && self.boot != to.boot
    }

    /// Returns whether `to` drops or changes a filesystem of `self`.
    fn remounts(&self, to: &System) -> bool {
        !to.mounts.is_empty()
            && (self.mounts.iter()).any(|(at, mount)| to.mounts.get(at) != Some(mount))
    }

    /// Returns what differs from `self` to `to`, each as a few words: `reboots: boot changes`
    /// and `reboots: mounts change` where [`System::reboots`]; each kept path added or removed, `kept /var/lib/web added`;
    /// each input that moved, `nixpkgs e713fda → 1b2c3d4`; the parts added, changed, moved and
    /// removed, a part removed under one path and added under another with the same source being
    /// moved; each user added or removed; the managed files added, changed and removed; parts and
    /// files by name up to [`LISTED`] of one change and counted past it; each secret added,
    /// removed or changed; and each unit added, removed or regranted.
    #[must_use]
    pub fn changes(&self, to: &System) -> Vec<String> {
        let mut changes = Vec::new();
        if self.boots(to) {
            changes.push(String::from("reboots: boot changes"));
        }
        if self.remounts(to) {
            changes.push(String::from("reboots: mounts change"));
        }
        let kept = |system: &System| -> BTreeMap<String, ()> {
            let kept = system
                .persistence
                .iter()
                .flat_map(|persistence| &persistence.kept);
            kept.map(|path| (path.clone(), ())).collect()
        };
        let kept = (kept(self), kept(to));
        changes.extend(set("kept", paired(&kept.0, &kept.1)));
        for (input, values) in paired(&self.inputs, &to.inputs) {
            match values {
                (Some(before), Some(after)) if before != after => {
                    changes.push(format!("{input} {before} → {after}"));
                }
                values => {
                    changes.extend(change(values).map(|change| format!("input {input} {change}")))
                }
            }
        }
        let sourced = |system: &System| -> BTreeMap<String, Source> {
            let modules = system.modules.iter();
            modules
                .map(|module| (module.clone(), system.sources.get(module).cloned()))
                .collect()
        };
        let modules = (sourced(self), sourced(to));
        changes.extend(counted("module", moved(paired(&modules.0, &modules.1))));
        let users = |system: &System| -> BTreeMap<String, ()> {
            system
                .users
                .iter()
                .map(|user| (user.to_string(), ()))
                .collect()
        };
        let users = (users(self), users(to));
        changes.extend(set("user", paired(&users.0, &users.1)));
        let files = |system: &System| -> BTreeMap<String, Source> {
            let files = system.files.iter();
            files
                .map(|file| (file.to_string(), system.sources.get(&file.source).cloned()))
                .collect()
        };
        let files = (files(self), files(to));
        let files = paired(&files.0, &files.1).filter_map(|(name, values)| {
            let change = change(values)?;
            Some((change, format!("{name} {change}")))
        });
        changes.extend(counted("file", files));
        changes.extend(set("secret", paired(&self.secrets, &to.secrets)));
        let units = |system: &System| -> BTreeMap<String, Unit> {
            let units = system.units.iter();
            units
                .map(|(name, unit)| (name.to_string(), unit.clone()))
                .collect()
        };
        let units = (units(self), units(to));
        changes.extend(set("unit", paired(&units.0, &units.1)));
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

/// Returns each of `paired`'s `kind` added, changed or removed, as `user alice added`.
fn set<'a, V: PartialEq + 'a>(
    kind: &'a str,
    paired: impl Iterator<Item = (&'a String, (Option<&'a V>, Option<&'a V>))> + 'a,
) -> impl Iterator<Item = String> + 'a {
    paired.filter_map(move |(name, values)| Some(format!("{kind} {name} {}", change(values)?)))
}

/// The source of a part or file in the store, when the system's configuration names one.
type Source = Option<String>;

/// Returns each of `paired`'s parts that differs, as `(change, words)`: a part removed whose
/// source is that of a part added is moved, `modules/zsh → modules/shell/zsh`.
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
                changes.extend(change(values).map(|change| (change, format!("{name} {change}"))));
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
    let added = added
        .into_iter()
        .map(|(name, _)| ("added", format!("{name} added")));
    changes.extend(added);
    changes
}

/// Returns `changes` of `kind`, each `(change, words)`, in the order added, changed, moved,
/// removed: by its words while one change lists at most [`LISTED`], and else counted, as
/// `4 files changed`.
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
        (Some(before), Some(after)) if before != after => Some("changed"),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::Path;

    use expect_test::expect;
    use provider::Value;

    use super::*;

    /// The `configuration.json` of the fixture's host `host`, as the `composed` check writes it.
    pub(crate) fn composed(host: &str) -> System {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/composed")
            .join(host)
            .join(FILE);
        let text = fs::read_to_string(&path).expect("the committed configuration");
        serde_json::from_str(&text).expect("a system's configuration")
    }

    // What Nix writes of the fixture reads as a `System`: `dev-5`'s unit `web` with its grant
    // and what it requires, `local-server`'s unit `builder`, and the Mac's configuration.
    #[test]
    fn composed_configurations_read_back() {
        let web = composed("dev-5");
        let unit = &web.units[&"web".parse::<Name>().expect("a name")];
        assert_eq!(unit.service, "web");
        assert_eq!(unit.grant.read[0].to_string(), "notes/shared");
        assert_eq!(unit.grant.serves[0].to_string(), "locket/http/1");
        assert_eq!(web.secrets.get("locket"), None);
        assert!(!web.requirements.names.is_empty());
        assert!(web.persistence.is_some());
        let builder = composed("local-server");
        assert_eq!(builder.units.len(), 1);
        let laptop = composed("laptop");
        assert_eq!(
            laptop.units[&"builder".parse::<Name>().expect("a name")].service,
            "locket-builder"
        );
        assert!(laptop.mounts.is_empty());
    }

    // Every host's requirements read back: each NixOS host requires its endpoint's UDP port,
    // `net::PORT`, and the Mac none; `dev-5` requires a record of its signing key `dkim`.
    #[test]
    fn requirements_read_back() {
        for host in ["dev-3", "dev-5", "laptop", "local-server"] {
            let udp = composed(host).requirements.ports.udp;
            let admits = udp.iter().any(|range| range.contains(&net::PORT));
            assert_eq!(admits, host != "laptop", "{host}");
        }
        let records = composed("dev-5").requirements.records;
        let dkim = Value::PublicKey {
            public_key: String::from("dkim"),
        };
        assert!(records.iter().any(|record| record.value == dkim));
    }

    // Each change between two systems reads as a few words: a unit regranted, a part moved, an
    // input moved, a user added, a secret removed and a mount changed.
    #[test]
    fn changes_name_what_differs() {
        let mut from = composed("dev-5");
        from.inputs
            .insert(String::from("nixpkgs"), String::from("e713fda"));
        let mut to = from.clone();
        let web: Name = "web".parse().expect("a name");
        to.units.get_mut(&web).expect("the unit").grant.read.clear();
        let source = from.sources.get(&from.modules[0]).cloned();
        to.modules[0] = String::from("modules/moved/part.nix");
        to.sources
            .extend(source.map(|source| (to.modules[0].clone(), source)));
        to.inputs
            .insert(String::from("nixpkgs"), String::from("1b2c3d4"));
        to.users.push("sam".parse().expect("a user"));
        to.secrets.insert(String::from("token"), SecretKind::Sealed);
        let root = to.mounts.get_mut("/").expect("the root");
        root.options.push_str(",noatime");
        expect![[r#"
            reboots: mounts change
            nixpkgs e713fda → 1b2c3d4
            module modules/default/ssh → modules/moved/part.nix
            user sam added
            secret token added
            unit web changed"#]]
        .assert_eq(&from.changes(&to).join("\n"));
        assert!(from.reboots(&to));
        assert!(from.changes(&from).is_empty());
    }

    // A dropped or changed mount reboots and a system with no mounts changes none; each kept
    // path added or removed is named.
    #[test]
    fn dropped_mount_reboots_and_kept_paths_are_named() {
        let bind = |what: &str| Mount {
            what: what.to_owned(),
            kind: String::from("none"),
            options: String::from("bind"),
        };
        let system = |mounts: &[(&str, &str)], kept: &[&str]| System {
            mounts: (mounts.iter())
                .map(|(at, what)| ((*at).to_owned(), bind(what)))
                .collect(),
            persistence: (!kept.is_empty()).then(|| Persistence {
                root: String::from("/pool"),
                kept: kept.iter().map(|path| (*path).to_owned()).collect(),
            }),
            ..System::default()
        };
        let binds = system(&[("/nix", "/pool/nix"), ("/var", "/pool/var")], &[]);
        let mounts = [
            ("/nix", "/pool/nix"),
            ("/var/lib/nixos", "/pool/var/lib/nixos"),
        ];
        let kept = system(&mounts, &["/var/lib/nixos", "/var/lib/stalwart"]);
        let fewer = system(&mounts, &["/var/lib/nixos", "/var/log"]);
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
        let none = System::default();
        assert!(!none.reboots(&kept));
        assert!(!kept.reboots(&none));
    }

    // Another kernel, initrd or command line reboots; a system that states no boot changes none.
    #[test]
    fn another_boot_reboots() {
        let system = |kernel: &str| System {
            boot: Some(Boot {
                kernel: kernel.to_owned(),
                initrd: String::from("/nix/store/b-initrd/initrd"),
                params: String::from("console=ttyS0"),
            }),
            ..System::default()
        };
        let (before, after) = (
            system("/nix/store/a-linux-6.18/Image"),
            system("/nix/store/c-linux-7.3/Image"),
        );
        assert!(!before.reboots(&before));
        assert!(before.reboots(&after));
        assert!(System::default().reboots(&after));
        assert!(!before.reboots(&System::default()));
        assert_eq!(before.changes(&after), ["reboots: boot changes"]);
    }

    // Forty parts moved from one directory to another, each with its source, are one counted
    // line.
    #[test]
    fn modules_moved_together_are_counted() {
        let system = |directory: &str| {
            let modules: Vec<String> = (0..40)
                .map(|index| format!("{directory}/{index}"))
                .collect();
            let sources = (modules.iter().enumerate())
                .map(|(index, module)| (module.clone(), format!("/nix/store/{index}")))
                .collect();
            System {
                modules,
                sources,
                ..System::default()
            }
        };
        let changes = system("modules/shell").changes(&system("modules/tools"));
        assert_eq!(changes, ["40 modules moved"]);
    }
}
