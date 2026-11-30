//! The cluster's flake: its inputs and the `flake.nix` derived from them. `[cluster]` names
//! `nixpkgs`, `nix-darwin` and `belmont` by their keys, and a fragment states its own beside its
//! modules, `inputs.<name> = "<flake reference>";`, which its modules read as `inputs.<name>`.
//! One name holds one reference across the declaration. [`lock`] writes `flake.nix` beside
//! `cluster.toml`, holding the inputs alone, and nix locks it into `flake.lock`, which tells the
//! inputs each input declares and so which of them follow the cluster's.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use lock::{CLUSTERS, Declaration, MANIFEST};
use nix::{Expression, FileSystemObject, FlakeRef, LockFile};

use crate::error::{Error, Result};

/// The file the cluster's inputs are derived into, beside `cluster.toml`.
const FLAKE: &str = "flake.nix";

/// The file nix locks the cluster's inputs into, beside `flake.nix`.
const FLAKE_LOCK: &str = "flake.lock";

/// The line `flake.nix` opens with.
const HEADER: &str = "# Written by `belmont` from cluster.toml and the inputs its modules state.\n";

/// The expression whose attribute `fragments` reads each fragment's inputs: `inputs` of each
/// module of `modules`, a TOML list below the infra directory `infra`, by the module's path. A
/// fragment that states none states `{ }`.
const INPUTS: &str = r#"{ infra, modules }: {
  fragments = builtins.listToAttrs (map (module: {
    name = module;
    value = builtins.mapAttrs (
      name: reference:
      if builtins.isString reference then
        reference
      else
        throw "infra's `${module}` states the input `${name}` as other than a flake reference"
    ) ((import (/. + "${infra}/${module}")).inputs or { });
  }) (builtins.fromTOML modules).modules);
}"#;

/// The name of an input, as a flake names its inputs: a letter, then letters, digits, `_` and
/// `-`. `[cluster]` names three, `nixpkgs`, `nix-darwin` and `belmont`, by their keys, and a
/// fragment names each of its own as `inputs.<name>`, which its modules read.
///
/// `FromStr` and `Display` read and write the name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InputName(String);

impl InputName {
    /// The nixpkgs every host builds from.
    pub(crate) const NIXPKGS: &'static str = "nixpkgs";
    /// The nix-darwin that composes the darwin hosts.
    pub(crate) const NIX_DARWIN: &'static str = "nix-darwin";
    /// The belmont that evaluates the declaration.
    pub(crate) const BELMONT: &'static str = "belmont";

    /// Returns the name as written.
    #[must_use]
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for InputName {
    type Err = Error;

    /// Parses an input's name.
    ///
    /// # Errors
    ///
    /// [`Error::InputName`] for text other than a letter followed by letters, digits, `_` and
    /// `-`.
    fn from_str(text: &str) -> Result<Self> {
        let mut characters = text.chars();
        let first = characters.next().is_some_and(|c| c.is_ascii_alphabetic());
        let rest = characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if first && rest {
            Ok(InputName(text.to_owned()))
        } else {
            Err(Error::InputName(text.to_owned()))
        }
    }
}

impl fmt::Display for InputName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// The inputs [`Cluster::new`](crate::Cluster::new) has nix lock again beside those `flake.lock` lacks, as
/// `nix flake update` takes them: every input, or the inputs it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// Every input.
    Every,
    /// The inputs named, none when the set is empty.
    Named(BTreeSet<InputName>),
}

impl Default for Update {
    /// Returns the update that locks again no input `flake.lock` holds.
    fn default() -> Self {
        Update::Named(BTreeSet::new())
    }
}

/// One input of the derived flake: its reference, and the cluster's inputs its own inputs of the
/// same names follow.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Input {
    name: InputName,
    reference: FlakeRef,
    follows: Vec<InputName>,
}

/// The cluster's `flake.nix`: its inputs alone, the cluster's first and then the fragments', and
/// no outputs. Each input's own input named as a cluster input follows the cluster's, where the
/// lock shows the input declares it: a cluster input may follow those before it, and a fragment's
/// input every one.
///
/// `Display` writes the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Flake {
    inputs: Vec<Input>,
}

impl Flake {
    /// Returns the flake of the cluster inputs `cluster`, in their order, and the fragments'
    /// inputs `fragments`, each by name, with the follows `lock` shows each input declares. An
    /// input `lock` lacks follows none.
    fn new(
        cluster: impl IntoIterator<Item = (InputName, FlakeRef)>,
        fragments: impl IntoIterator<Item = (InputName, FlakeRef)>,
        lock: Option<&LockFile>,
    ) -> Self {
        let input = |name: InputName, reference, followed: &[InputName]| {
            let declared: BTreeSet<&str> = lock
                .and_then(|lock| lock.inputs(name.as_str()))
                .into_iter()
                .flatten()
                .collect();
            let follows = followed
                .iter()
                .filter(|followed| declared.contains(followed.as_str()))
                .cloned()
                .collect();
            Input {
                name,
                reference,
                follows,
            }
        };
        let mut inputs = Vec::new();
        let mut followed = Vec::new();
        for (name, reference) in cluster {
            inputs.push(input(name.clone(), reference, followed.as_slice()));
            followed.push(name);
        }
        inputs.extend(
            fragments
                .into_iter()
                .map(|(name, reference)| input(name, reference, followed.as_slice())),
        );
        Flake { inputs }
    }
}

/// Returns `text` as a nix string literal.
fn quoted(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace("${", "\\${");
    format!("\"{escaped}\"")
}

impl fmt::Display for Flake {
    /// Writes `flake.nix`: a header line, then the flake.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(HEADER)?;
        writeln!(f, "{{")?;
        writeln!(f, "  inputs = {{")?;
        for input in &self.inputs {
            writeln!(f, "    {} = {{", quoted(input.name.as_str()))?;
            writeln!(f, "      url = {};", quoted(&input.reference.to_string()))?;
            for followed in &input.follows {
                let followed = quoted(followed.as_str());
                writeln!(f, "      inputs.{followed}.follows = {followed};")?;
            }
            writeln!(f, "    }};")?;
        }
        writeln!(f, "  }};")?;
        writeln!(f, "  outputs = _: {{ }};")?;
        writeln!(f, "}}")
    }
}

/// Returns the `path` flake reference of the directory `path`, its characters that a URL reserves
/// percent-encoded.
fn path_reference(path: &Path) -> FlakeRef {
    let mut text = String::from("path:");
    for character in path.to_string_lossy().chars() {
        match character {
            '%' | '?' | '#' | ' ' | '&' => text.push_str(&format!("%{:02X}", u32::from(character))),
            character => text.push(character),
        }
    }
    FlakeRef::from(text)
}

/// Returns the lock file at `path`, or `None` when it is absent.
///
/// # Errors
///
/// [`Error::Io`] when it fails to read, and [`Error::Lock`] when it fails to parse.
fn read_lock(path: &Path) -> Result<Option<LockFile>> {
    let bytes = match fs_err::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| Error::Lock {
            path: path.to_owned(),
            source,
        })
}

/// The list of modules [`INPUTS`] reads, as TOML.
#[derive(serde::Serialize)]
struct Modules<'a> {
    modules: BTreeSet<&'a str>,
}

/// Derives the flake of the cluster `declaration` declares with `belmont` as its belmont, writes
/// it beside `cluster.toml` in the infra directory `infra` when it changed, and has nix lock it
/// into `flake.lock`, locking again the inputs `update` names; returns the directory of both
/// files, which the store holds as the cluster's flake.
///
/// The inputs are `[cluster]`'s and those the fragments the hosts import state, which one
/// evaluation of nix over the infra directory on disk reads. An input no fragment states any
/// longer leaves `flake.nix`, and nix drops it from `flake.lock`. An input follows a cluster
/// input only where `flake.lock` shows it declares one; when the lock nix writes shows other
/// follows than the flake it locked, as for an input new to it, the flake is written and locked
/// again with them.
///
/// # Errors
///
/// [`Error::Inputs`] when an input's name breaks its grammar or one name is stated with two
/// references, [`Error::Nix`] when a fragment fails to evaluate or nix fails to lock the flake,
/// as it does for a name `update` holds that is no input, [`Error::Lock`] when `flake.lock`
/// fails to parse, and [`Error::Io`] when a file fails to read or write.
pub(crate) async fn lock(
    declaration: &Declaration,
    infra: &Path,
    belmont: &FlakeRef,
    update: &Update,
) -> Result<FileSystemObject> {
    let infra = fs_err::canonicalize(infra)?;
    let dir = infra.join(CLUSTERS).join(declaration.name().as_str());
    let modules: BTreeSet<&str> = declaration
        .hosts()
        .flat_map(lock::Host::modules)
        .map(String::as_str)
        .collect();
    let modules = toml::to_string(&Modules { modules }).map_err(|error| {
        Error::Inputs(format!("expected the modules to render as TOML: {error}"))
    })?;
    let stated: BTreeMap<String, BTreeMap<String, String>> = Expression::new(INPUTS)
        .argstr("infra", infra.display())
        .arg_from_stdin("modules", modules)
        .value("fragments")
        .await?;

    let named = |name: &str, reference: &FlakeRef| (InputName(name.to_owned()), reference.clone());
    let cluster: Vec<(InputName, FlakeRef)> =
        [Some(named(InputName::NIXPKGS, declaration.nixpkgs()))]
            .into_iter()
            .chain([declaration
                .nix_darwin()
                .map(|reference| named(InputName::NIX_DARWIN, reference))])
            .chain([Some(named(InputName::BELMONT, belmont))])
            .flatten()
            .collect();
    let manifest = format!("{CLUSTERS}/{}/{MANIFEST}", declaration.name());
    let mut declared: BTreeMap<InputName, (FlakeRef, String)> = cluster
        .iter()
        .map(|(name, reference)| (name.clone(), (reference.clone(), manifest.clone())))
        .collect();
    let mut fragments = BTreeMap::new();
    for (module, stated) in stated {
        for (name, reference) in stated {
            let name: InputName = name
                .parse()
                .map_err(|error| Error::Inputs(format!("infra's `{module}`: {error}")))?;
            let reference = FlakeRef::from(reference);
            if let Some((held, other)) = declared.get(&name) {
                if *held != reference {
                    return Err(Error::Inputs(format!(
                        "expected one reference for the input `{name}`, found `{held}` in \
                         `{other}` and `{reference}` in `{module}`"
                    )));
                }
                continue;
            }
            declared.insert(name.clone(), (reference.clone(), module.clone()));
            fragments.insert(name, reference);
        }
    }
    let path = dir.join(FLAKE);
    let lock_path = dir.join(FLAKE_LOCK);
    let flake = |lock: Option<&LockFile>| {
        Flake::new(cluster.iter().cloned(), fragments.clone(), lock).to_string()
    };
    let mut text = flake(read_lock(&lock_path)?.as_ref());
    let written = match fs_err::read_to_string(&path) {
        Ok(written) => Some(written),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if written.as_deref() != Some(text.as_str()) {
        fs_err::write(&path, &text)?;
    }
    let reference = path_reference(&dir);
    match update {
        Update::Every => reference.update(std::iter::empty::<&str>()).await?,
        Update::Named(names) if names.is_empty() => reference.lock().await?,
        Update::Named(names) => reference.update(names).await?,
    }
    let locked = flake(read_lock(&lock_path)?.as_ref());
    if locked != text {
        text = locked;
        fs_err::write(&path, &text)?;
        reference.lock().await?;
    }
    let regular = |contents: Vec<u8>| FileSystemObject::Regular {
        executable: false,
        contents,
    };
    Ok(FileSystemObject::Directory(BTreeMap::from([
        (OsString::from(FLAKE), regular(text.into_bytes())),
        (
            OsString::from(FLAKE_LOCK),
            regular(fs_err::read(dir.join(FLAKE_LOCK))?),
        ),
    ])))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::cluster::tests::{copy, fixture, known_root};

    // A fragment states its inputs beside its modules, and the cluster's flake.nix holds them with
    // `[cluster]`'s, each following the cluster's inputs it declares; nix locks it into flake.lock beside
    // cluster.toml, and the flake's directory holds both. Dropping the bundle drops its input, and
    // one name stated with two references is refused, naming both files.
    #[tokio::test]
    #[ignore = "needs nix to read the fragments and lock the flake"]
    async fn flake_holds_the_inputs_the_fragments_state() {
        let belmont = FlakeRef::from(String::from("github:012-dev/belmont"));
        let infra = tempfile::tempdir().expect("a directory");
        copy(&fixture(), infra.path());
        let cluster = infra.path().join("clusters/dev");
        let open = || Declaration::open(&cluster, &known_root()).expect("the fixture");
        let declaration = open();
        assert_eq!(declaration.belmont(), &belmont);
        let locked = lock(&declaration, infra.path(), &belmont, &Update::default())
            .await
            .expect("the flake");
        let flake = fs::read_to_string(cluster.join(FLAKE)).expect("flake.nix");
        assert!(
            flake.contains("url = \"github:something-in-reality/alt\";"),
            "{flake}"
        );
        assert!(
            flake.contains("inputs.\"nixpkgs\".follows = \"nixpkgs\";"),
            "{flake}"
        );
        let FileSystemObject::Directory(entries) = locked else {
            panic!("a directory");
        };
        let names: Vec<_> = entries.keys().collect();
        assert_eq!(names, [FLAKE_LOCK, FLAKE]);

        let manifest = cluster.join(MANIFEST);
        let text = fs::read_to_string(&manifest).expect("cluster.toml");
        let text = text.replacen(
            "modules = [\"apps\", \"shell\"]",
            "modules = [\"shell\"]",
            1,
        );
        fs::write(&manifest, text).expect("cluster.toml");
        lock(&open(), infra.path(), &belmont, &Update::default())
            .await
            .expect("the flake");
        let flake = fs::read_to_string(cluster.join(FLAKE)).expect("flake.nix");
        assert!(!flake.contains("alt"), "{flake}");

        let infra = tempfile::tempdir().expect("a directory");
        copy(&fixture(), infra.path());
        fs::write(
            infra.path().join("modules/shell/alt.nix"),
            "{ inputs.alt = \"github:example/alt\"; }\n",
        )
        .expect("a fragment");
        let declaration = Declaration::open(infra.path().join("clusters/dev"), &known_root())
            .expect("the fixture");
        let refusal = lock(&declaration, infra.path(), &belmont, &Update::default())
            .await
            .expect_err("one input of two references");
        assert_eq!(
            refusal.to_string(),
            "expected one reference for the input `alt`, found `github:something-in-reality/alt` \
             in `modules/apps/alt` and `github:example/alt` in `modules/shell/alt.nix`"
        );
    }

    fn input(name: &str, reference: &str) -> (InputName, FlakeRef) {
        (
            name.parse().expect("an input's name"),
            FlakeRef::from(reference.to_owned()),
        )
    }

    // The flake holds the cluster's inputs, then each fragment's. Where the lock shows an input
    // declares a cluster input, a cluster input's follows one before it and a fragment's input's
    // follows any; an input the lock lacks follows none.
    #[test]
    fn flake_follows_the_clusters_inputs_each_input_declares() {
        let cluster = [
            input("nixpkgs", "github:NixOS/nixpkgs/nixos-unstable"),
            input("nix-darwin", "github:nix-darwin/nix-darwin"),
            input("belmont", "path:/nix/store/x-source?narHash=sha256-A="),
        ];
        let fragments = [input("alt", "github:something-in-reality/alt")];
        let lock: LockFile = serde_json::from_str(
            r#"{
              "nodes": {
                "nixpkgs": {},
                "nix-darwin": { "inputs": { "nixpkgs": ["nixpkgs"] } },
                "belmont": { "inputs": { "nixpkgs": ["nixpkgs"], "nix-darwin": ["nix-darwin"], "crane": "crane" } },
                "crane": {},
                "alt": { "inputs": { "belmont": ["belmont"], "systems": "systems" } },
                "systems": {},
                "root": { "inputs": { "nixpkgs": "nixpkgs", "nix-darwin": "nix-darwin", "belmont": "belmont", "alt": "alt" } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .expect("a lock file");
        let unlocked = Flake::new(cluster.clone(), fragments.clone(), None);
        assert!(unlocked.inputs.iter().all(|input| input.follows.is_empty()));
        let flake = Flake::new(cluster, fragments, Some(&lock));
        assert_eq!(
            flake.to_string(),
            r#"# Written by `belmont` from cluster.toml and the inputs its modules state.
{
  inputs = {
    "nixpkgs" = {
      url = "github:NixOS/nixpkgs/nixos-unstable";
    };
    "nix-darwin" = {
      url = "github:nix-darwin/nix-darwin";
      inputs."nixpkgs".follows = "nixpkgs";
    };
    "belmont" = {
      url = "path:/nix/store/x-source?narHash=sha256-A=";
      inputs."nixpkgs".follows = "nixpkgs";
      inputs."nix-darwin".follows = "nix-darwin";
    };
    "alt" = {
      url = "github:something-in-reality/alt";
      inputs."belmont".follows = "belmont";
    };
  };
  outputs = _: { };
}
"#
        );
    }

    #[test]
    fn reference_is_a_nix_string() {
        assert_eq!(quoted(r#"a"b\c${d}"#), r#""a\"b\\c\${d}""#);
    }

    #[test]
    fn path_reference_encodes_what_a_url_reserves() {
        assert_eq!(
            path_reference(Path::new("/Users/someone/my infra/clusters/dev")).to_string(),
            "path:/Users/someone/my%20infra/clusters/dev"
        );
    }

    #[test]
    fn input_name_is_a_flakes_input_name() {
        for text in ["nixpkgs", "nix-darwin", "alt", "home_manager2"] {
            let name: InputName = text.parse().expect(text);
            assert_eq!(name.to_string(), text);
        }
        for text in ["", "2nixpkgs", "-a", "a.b", "a b"] {
            let refusal = text.parse::<InputName>().expect_err(text);
            assert!(matches!(refusal, Error::InputName(_)), "{refusal}");
        }
    }
}
