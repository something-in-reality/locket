//! The locket's flake: its inputs and the `flake.nix` derived from them. `[locket]` names
//! `nixpkgs` and `nix-darwin` by their keys, the input `locket` is the running locket's own
//! [`source`], and a `.nix` file states its own beside its modules,
//! `inputs.<name> = "<flake reference>";`, which its modules read as `inputs.<name>`. Each app a
//! host runs is the input `app-<app>`, its file's `source`. One name holds one reference across
//! the locket. [`lock`] writes `flake.nix` in a scratch directory,
//! holding the inputs and the outputs that compose each host ([`OUTPUTS`]), and nix locks it into
//! `flake.lock` there, which tells the inputs each input declares and so which of them follow the
//! locket's. The locket keeps the lock beside its file, as `locket.lock` or `chain/<name>.lock`.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use declaration::Locket;
use nix::{Expression, FileSystemObject, FlakeRef, LockFile};

use crate::error::{Error, Result};

/// The file the locket's inputs are derived into, in the locket's flake.
pub const FLAKE: &str = "flake.nix";

/// The file nix locks the locket's inputs into, beside `flake.nix` in the locket's flake: the
/// declaration keeps it as `chain/<name>.lock`.
pub const FLAKE_LOCK: &str = "flake.lock";

/// The line `flake.nix` opens with.
const HEADER: &str =
    "# Written by `locket` from the locket's file and the inputs its modules state.\n";

/// The entries of a directory in the store, by name.
pub(crate) type Directory = BTreeMap<OsString, FileSystemObject>;

/// Returns the flake reference of this locket's own source, the locket input of every flake it
/// derives: `LOCKET_SOURCE` at compile time, the store path of the source a nix build compiles,
/// or else the git checkout this crate is compiled in. The configurations, the log's records
/// and the hosts' processes a locket derives are of its own source, so the hosts run the
/// locket that deploys them.
pub(crate) fn source() -> FlakeRef {
    source_of(option_env!("LOCKET_SOURCE"))
}

/// Returns the flake reference of `stated`, the `LOCKET_SOURCE` of the build, or else of the
/// git checkout this crate is compiled in.
fn source_of(stated: Option<&str>) -> FlakeRef {
    match stated {
        Some(source) => FlakeRef::from(source.to_owned()),
        None => {
            let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(2)
                .expect("the crate is two directories below the checkout");
            FlakeRef::from(format!("git+file://{}", checkout.display()))
        }
    }
}

/// The `outputs` of the locket's flake: locket's `lib.outputs`, which composes the system of each
/// file of `hosts/` and of `bases/` in the flake's tree over the declaration tree `infrastructure`
/// references.
const OUTPUTS: &str = "  outputs = inputs: inputs.locket.lib.outputs inputs;\n";

/// The expression whose attribute `inputs` reads each module's inputs: `inputs` of each module of
/// `modules`, a TOML list below the declaration `infrastructure`, by the module's
/// path. A module that states none states `{ }`.
const INPUTS: &str = r#"{ infrastructure, modules }: {
  inputs = builtins.listToAttrs (map (module: {
    name = module;
    value = builtins.mapAttrs (
      name: reference:
      if builtins.isString reference then
        reference
      else
        throw "invalid input `${name}` of module `${module}`: not a flake reference"
    ) ((import (/. + "${infrastructure}/${module}")).inputs or { });
  }) (builtins.fromTOML modules).modules);
}"#;

/// The name of an input, as a flake names its inputs: a letter, then letters, digits, `_` and
/// `-`. Three are the locket's, `nixpkgs`, `nix-darwin` and `locket`, and a `.nix` file names
/// each of its own as `inputs.<name>`, which its modules read.
///
/// `FromStr` and `Display` read and write the name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InputName(String);

impl InputName {
    /// The nixpkgs every host builds from.
    pub(crate) const NIXPKGS: &'static str = "nixpkgs";
    /// The nix-darwin that composes the darwin hosts.
    pub(crate) const NIX_DARWIN: &'static str = "nix-darwin";
    /// The locket that evaluates the locket's file: this locket's [`source`].
    pub(crate) const LOCKET: &'static str = "locket";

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

/// The inputs [`update`] has nix lock again, as `nix flake update` takes them: every input, or
/// the inputs named. [`lock`] locks the inputs `flake.lock` lacks or holds of another reference.
///
/// `From<Vec<InputName>>` reads the names a command line gives: none is every input.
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

impl From<Vec<InputName>> for Update {
    /// Returns the update of `names`: every input when it is empty.
    fn from(names: Vec<InputName>) -> Self {
        if names.is_empty() {
            Update::Every
        } else {
            Update::Named(names.into_iter().collect())
        }
    }
}

/// An input whose locked revision [`update`] changed: its name, and its revision before and
/// after, `None` where `flake.lock` lacked it or dropped it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    /// The input's name.
    pub input: String,
    /// The revision `flake.lock` held.
    pub before: Option<String>,
    /// The revision `flake.lock` holds.
    pub after: Option<String>,
}

/// One input of the derived flake: its reference, and the locket's inputs its own inputs of the
/// same names follow.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Input {
    name: InputName,
    reference: FlakeRef,
    follows: Vec<InputName>,
}

/// The locket's `flake.nix`: its inputs alone, the locket's first, then the modules', then the
/// apps', and no outputs. Each input's own input named as a locket input follows the locket's,
/// where the lock shows the input declares it: a locket input may follow those before it, and a
/// module's input every one. An app's input follows none: it builds as its own repository's
/// lock pins it.
///
/// `Display` writes the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inputs {
    inputs: Vec<Input>,
}

impl Inputs {
    /// Returns the flake of the locket's inputs `locket_inputs`, in their order, the modules'
    /// inputs `modules` and the apps' `apps`, each by name, with the follows `lock` shows each
    /// locket and module input declares. An input `lock` lacks follows none.
    fn new(
        locket_inputs: impl IntoIterator<Item = (InputName, FlakeRef)>,
        modules: impl IntoIterator<Item = (InputName, FlakeRef)>,
        apps: impl IntoIterator<Item = (InputName, FlakeRef)>,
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
        for (name, reference) in locket_inputs {
            inputs.push(input(name.clone(), reference, followed.as_slice()));
            followed.push(name);
        }
        inputs.extend(
            modules
                .into_iter()
                .map(|(name, reference)| input(name, reference, followed.as_slice())),
        );
        inputs.extend(apps.into_iter().map(|(name, reference)| Input {
            name,
            reference,
            follows: Vec::new(),
        }));
        Inputs { inputs }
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

impl fmt::Display for Inputs {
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
        f.write_str(OUTPUTS)?;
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

/// Derives the flake of the locket `declaration` declares, writes it in a scratch directory, and
/// has nix lock it there into `flake.lock`, locking again the inputs `update` names; keeps the lock
/// as `chain/<name>.lock` in the declaration `infrastructure` when it changed, and returns both
/// files by name, the locket's flake.
///
/// The inputs are `[locket]`'s and those the modules the hosts and `[locket] modules` import
/// state, which one evaluation of nix over the declaration on disk reads. An input no module
/// states any longer leaves `flake.nix`, and nix drops it from the lock. An input follows a locket input only where
/// the lock shows it declares one; when the lock nix writes shows other follows than the flake it
/// locked, as for an input new to it, the flake is written and locked again with them.
///
/// # Errors
///
/// [`Error::Module`] when an input's name breaks its grammar, [`Error::Inputs`] when one name is
/// stated with two references, [`Error::Nix`] when a module fails to evaluate or nix fails to lock
/// the flake, as it does for a name `update` holds that is no input, [`Error::Lock`] when
/// the lock fails to parse, and [`Error::Io`] when a file fails to read or write.
async fn lock(declaration: &Locket, infrastructure: &Path, update: &Update) -> Result<Directory> {
    let infrastructure = fs_err::canonicalize(infrastructure)?;
    let kept = infrastructure.join(declaration::lock(declaration.file()));
    let modules: BTreeSet<&str> = declaration
        .hosts()
        .flat_map(declaration::Host::modules)
        .chain(declaration.modules())
        .map(String::as_str)
        .collect();
    let modules = toml::to_string(&Modules { modules }).map_err(Error::Modules)?;
    let stated: BTreeMap<String, BTreeMap<String, String>> = Expression::new(INPUTS)
        .argstr("infrastructure", infrastructure.display())
        .arg_from_stdin("modules", modules)
        .value("inputs")
        .await?;

    let named = |name: &str, reference: &FlakeRef| (InputName(name.to_owned()), reference.clone());
    let locket_inputs: Vec<(InputName, FlakeRef)> =
        [Some(named(InputName::NIXPKGS, declaration.nixpkgs()))]
            .into_iter()
            .chain([declaration
                .nix_darwin()
                .map(|reference| named(InputName::NIX_DARWIN, reference))])
            .chain([Some(named(InputName::LOCKET, &source()))])
            .flatten()
            .collect();
    // Each input with where it is stated, as a mismatch names it.
    let manifest = format!("in `{}`", declaration.file().display());
    let mut declared: BTreeMap<InputName, (FlakeRef, String)> = locket_inputs
        .iter()
        .map(|(name, reference)| {
            let stated = if name.as_str() == InputName::LOCKET {
                String::from("as the running `locket`'s source")
            } else {
                manifest.clone()
            };
            (name.clone(), (reference.clone(), stated))
        })
        .collect();
    let mut modules = BTreeMap::new();
    for (module, stated) in stated {
        for (name, reference) in stated {
            let name: InputName = name.parse().map_err(|source| Error::Module {
                module: module.clone(),
                source: Box::new(source),
            })?;
            let reference = FlakeRef::from(reference);
            if let Some((held, other)) = declared.get(&name) {
                if *held != reference {
                    return Err(Error::Inputs(format!(
                        "mismatched references for input `{name}`: `{held}` {other}, \
                         `{reference}` in `{module}`"
                    )));
                }
                continue;
            }
            declared.insert(name.clone(), (reference.clone(), format!("in `{module}`")));
            modules.insert(name, reference);
        }
    }
    let mut apps = BTreeMap::new();
    for app in declaration
        .hosts()
        .flat_map(declaration::Host::apps)
        .collect::<BTreeSet<_>>()
    {
        let name = InputName(format!("app-{app}"));
        let reference = declaration.apps()[app].source().clone();
        let path = app.path();
        if let Some((held, other)) = declared.get(&name) {
            return Err(Error::Inputs(format!(
                "mismatched references for input `{name}`: `{held}` {other}, `{reference}` in \
                 `{}`",
                path.display()
            )));
        }
        declared.insert(
            name.clone(),
            (reference.clone(), format!("in `{}`", path.display())),
        );
        apps.insert(name, reference);
    }
    let scratch = tempfile::tempdir()?;
    // The directory's real path: nix refuses a path reference that passes through a symlink, as
    // macOS's temporary directory does.
    let dir = fs_err::canonicalize(scratch.path())?;
    let path = dir.join(FLAKE);
    let lock_path = dir.join(FLAKE_LOCK);
    let before = match fs_err::read(&kept) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(bytes) = &before {
        fs_err::write(&lock_path, bytes)?;
    }
    let flake = |lock: Option<&LockFile>| {
        Inputs::new(
            locket_inputs.iter().cloned(),
            modules.clone(),
            apps.clone(),
            lock,
        )
        .to_string()
    };
    let mut text = flake(read_lock(&lock_path)?.as_ref());
    fs_err::write(&path, &text)?;
    let reference = path_reference(&dir);
    match update {
        Update::Every => reference.update(std::iter::empty::<&str>()).await?,
        Update::Named(names) if names.is_empty() => reference.lock().await?,
        Update::Named(names) => {
            reference
                .update(names.iter().map(InputName::as_str))
                .await?;
        }
    }
    let locked = flake(read_lock(&lock_path)?.as_ref());
    if locked != text {
        text = locked;
        fs_err::write(&path, &text)?;
        reference.lock().await?;
    }
    let lock_bytes = fs_err::read(&lock_path)?;
    if before.as_ref() != Some(&lock_bytes) {
        fs_err::write(&kept, &lock_bytes)?;
    }
    let regular = |contents: Vec<u8>| FileSystemObject::Regular {
        executable: false,
        contents,
    };
    Ok(BTreeMap::from([
        (OsString::from(FLAKE), regular(text.into_bytes())),
        (OsString::from(FLAKE_LOCK), regular(lock_bytes)),
    ]))
}

/// Locks the locket's flake as [`lock`] does, locking again the inputs `update` names, and
/// returns each input whose locked revision changed, in the order of their names.
///
/// # Errors
///
/// Each error of [`lock`].
pub async fn update(
    declaration: &Locket,
    infrastructure: &Path,
    update: &Update,
) -> Result<Vec<Moved>> {
    let lock_path = infrastructure.join(declaration::lock(declaration.file()));
    let before = read_lock(&lock_path)?;
    lock(declaration, infrastructure, update).await?;
    let after = read_lock(&lock_path)?;
    let revisions = |lock: &Option<LockFile>| {
        lock.as_ref().map_or_else(BTreeMap::new, |lock| {
            lock.revisions()
                .into_iter()
                .map(|(input, revision)| (input.to_owned(), revision.to_owned()))
                .collect::<BTreeMap<_, _>>()
        })
    };
    let (before, after) = (revisions(&before), revisions(&after));
    let inputs: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    Ok(inputs
        .into_iter()
        .filter(|input| before.get(*input) != after.get(*input))
        .map(|input| Moved {
            input: input.clone(),
            before: before.get(input).cloned(),
            after: after.get(input).cloned(),
        })
        .collect())
}

/// Locks the locket's flake as [`lock`] does, locking again no input.
///
/// # Errors
///
/// Each error of [`lock`].
pub(crate) async fn locked(declaration: &Locket, infrastructure: &Path) -> Result<Directory> {
    lock(declaration, infrastructure, &Update::default()).await
}

#[cfg(test)]
mod tests {
    use std::fs;

    use expect_test::expect;

    use super::*;
    use crate::flake::tests::{copy, fixture, known_root};

    // A `.nix` file states its inputs beside its modules, and the locket's flake.nix holds them
    // with the locket's, each following the locket's inputs it declares; nix locks it into
    // flake.lock, which the locket keeps as chain/<name>.lock, and the flake's directory holds
    // both. Dropping the module drops its input, and one name stated with two references is
    // refused, naming both places, `locket` among them.
    #[tokio::test]
    #[ignore = "needs nix to read the modules and lock the flake"]
    async fn flake_holds_the_inputs_the_modules_state() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        copy(&fixture(), infrastructure.path());
        let locket = infrastructure.path().join("chain/dev.toml");
        let open = || Locket::open(&locket, &known_root()).expect("the fixture");
        let declaration = open();
        let locked = lock(&declaration, infrastructure.path(), &Update::default())
            .await
            .expect("the flake");
        let flake = text(&locked[std::ffi::OsStr::new(FLAKE)]);
        assert!(
            flake.contains("url = \"github:something-in-reality/alt\";"),
            "{flake}"
        );
        assert!(
            flake.contains("inputs.\"nixpkgs\".follows = \"nixpkgs\";"),
            "{flake}"
        );
        let names: Vec<_> = locked.keys().collect();
        assert_eq!(names, [FLAKE_LOCK, FLAKE]);
        let kept = infrastructure
            .path()
            .join(declaration::lock(declaration.file()));
        assert!(kept.is_file(), "{}", kept.display());

        let text_of = fs::read_to_string(&locket).expect("the locket's file");
        let edited = text_of.replacen(
            "modules       = [\"default\", \"darwin\", \"laptop\", \"apps\", \"shell\"]",
            "modules       = [\"default\", \"darwin\", \"laptop\", \"shell\"]",
            1,
        );
        assert_ne!(edited, text_of);
        fs::write(&locket, edited).expect("the locket's file");
        let locked = lock(&open(), infrastructure.path(), &Update::default())
            .await
            .expect("the flake");
        let flake = text(&locked[std::ffi::OsStr::new(FLAKE)]);
        assert!(!flake.contains("alt"), "{flake}");

        let infrastructure = tempfile::tempdir().expect("a directory");
        copy(&fixture(), infrastructure.path());
        fs::write(
            infrastructure.path().join("modules/shell/alt.nix"),
            "{ inputs.alt = \"github:example/alt\"; }\n",
        )
        .expect("a .nix file");
        let declaration = Locket::open(infrastructure.path().join("chain/dev.toml"), &known_root())
            .expect("the fixture");
        let refusal = lock(&declaration, infrastructure.path(), &Update::default())
            .await
            .expect_err("one input of two references");
        assert!(matches!(refusal, Error::Inputs(_)), "{refusal:?}");
        let mut rendered = format!("{refusal}\n");

        fs::write(
            infrastructure.path().join("modules/shell/alt.nix"),
            "{ inputs.locket = \"github:example/locket\"; }\n",
        )
        .expect("a .nix file");
        let refusal = lock(&declaration, infrastructure.path(), &Update::default())
            .await
            .expect_err("locket is the running locket's");
        assert!(matches!(refusal, Error::Inputs(_)), "{refusal:?}");
        rendered.push_str(
            &refusal
                .to_string()
                .replace(&source().to_string(), "<source>"),
        );
        expect![[r#"
            mismatched references for input `alt`: `github:something-in-reality/alt` in `modules/apps/alt`, `github:example/alt` in `modules/shell/alt.nix`
            mismatched references for input `locket`: `<source>` as the running `locket`'s source, `github:example/locket` in `modules/shell/alt.nix`"#]]
        .assert_eq(&rendered);
    }

    fn text(object: &FileSystemObject) -> String {
        let FileSystemObject::Regular { contents, .. } = object else {
            panic!("expected a regular file");
        };
        String::from_utf8(contents.clone()).expect("UTF-8")
    }

    fn input(name: &str, reference: &str) -> (InputName, FlakeRef) {
        (
            name.parse().expect("an input's name"),
            FlakeRef::from(reference.to_owned()),
        )
    }

    // The flake holds the locket's inputs, then each module's, then each app's. Where the lock
    // shows an input declares a locket input, a locket input's follows one before it and a
    // module's input's follows any; an app's input follows none, and an input the lock lacks
    // follows none.
    #[test]
    fn flake_follows_the_clusters_inputs_each_input_declares() {
        let locket_inputs = [
            input("nixpkgs", "github:NixOS/nixpkgs/nixos-unstable"),
            input("nix-darwin", "github:nix-darwin/nix-darwin"),
            input("locket", "path:/nix/store/x-source?narHash=sha256-A="),
        ];
        let modules = [input("alt", "github:something-in-reality/alt")];
        let apps = [input("app-site", "github:o/site")];
        let lock: LockFile = serde_json::from_str(
            r#"{
              "nodes": {
                "nixpkgs": {},
                "nix-darwin": { "inputs": { "nixpkgs": ["nixpkgs"] } },
                "locket": { "inputs": { "nixpkgs": ["nixpkgs"], "nix-darwin": ["nix-darwin"], "crane": "crane" } },
                "crane": {},
                "alt": { "inputs": { "locket": ["locket"], "systems": "systems" } },
                "systems": {},
                "app-site": { "inputs": { "nixpkgs": "nixpkgs" } },
                "root": { "inputs": { "nixpkgs": "nixpkgs", "nix-darwin": "nix-darwin", "locket": "locket", "alt": "alt", "app-site": "app-site" } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .expect("a lock file");
        let unlocked = Inputs::new(locket_inputs.clone(), modules.clone(), apps.clone(), None);
        assert!(unlocked.inputs.iter().all(|input| input.follows.is_empty()));
        let flake = Inputs::new(locket_inputs, modules, apps, Some(&lock));
        assert_eq!(
            flake.to_string(),
            r#"# Written by `locket` from the locket's file and the inputs its modules state.
{
  inputs = {
    "nixpkgs" = {
      url = "github:NixOS/nixpkgs/nixos-unstable";
    };
    "nix-darwin" = {
      url = "github:nix-darwin/nix-darwin";
      inputs."nixpkgs".follows = "nixpkgs";
    };
    "locket" = {
      url = "path:/nix/store/x-source?narHash=sha256-A=";
      inputs."nixpkgs".follows = "nixpkgs";
      inputs."nix-darwin".follows = "nix-darwin";
    };
    "alt" = {
      url = "github:something-in-reality/alt";
      inputs."locket".follows = "locket";
    };
    "app-site" = {
      url = "github:o/site";
    };
  };
"#
            .to_owned()
                + OUTPUTS
                + "}\n"
        );
    }

    // A locket built by nix is of the source the build states; one cargo builds is of its own
    // checkout.
    #[test]
    fn source_is_the_stated_one_or_this_checkout() {
        let stated = "/nix/store/00000000000000000000000000000000-source";
        assert_eq!(source_of(Some(stated)).to_string(), stated);
        let source = source_of(None).to_string();
        let checkout = source.strip_prefix("git+file://").expect("a git checkout");
        let manifest = Path::new(checkout).join("crates/build/Cargo.toml");
        assert!(manifest.is_file(), "{source}");
    }

    #[test]
    fn reference_is_a_nix_string() {
        assert_eq!(quoted(r#"a"b\c${d}"#), r#""a\"b\\c\${d}""#);
    }

    #[test]
    fn path_reference_encodes_what_a_url_reserves() {
        assert_eq!(
            path_reference(Path::new("/Users/someone/my infrastructure/clusters/dev")).to_string(),
            "path:/Users/someone/my%20infrastructure/clusters/dev"
        );
    }

    // No name is every input, and names are those inputs.
    #[test]
    fn update_reads_the_names_a_command_line_gives() {
        let names = |names: &[&str]| -> Vec<InputName> {
            names.iter().map(|name| name.parse().expect(name)).collect()
        };
        assert_eq!(Update::from(Vec::new()), Update::Every);
        assert_eq!(
            Update::from(names(&["nixpkgs", "alt"])),
            Update::Named(names(&["alt", "nixpkgs"]).into_iter().collect())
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
