//! The locket's flake inputs and the `flake.nix` derived from them.
//!
//! `[locket]` states `nixpkgs` and `nix-darwin`, the input `locket` is the locket [`source`], and
//! a part states its own as `inputs.<name> = "<flake reference>";`; one name holds one reference
//! across the locket. [`lock`] writes `flake.nix` in a scratch directory and has nix lock it,
//! starting from the lock the locket keeps beside its file, as `locket.lock` or
//! `chain/<name>.lock`; the lock shows which inputs each input declares, and so which follow the
//! locket's. [`update`] and [`write_lock`] write the kept lock; nothing else does.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use declaration::Locket;
use identity::file;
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

/// Returns the flake reference of this locket's own source, the input `locket` of every flake the
/// running `locket` derives: `LOCKET_SOURCE` at compile time, the store path of the source a nix
/// build compiles, or else the git checkout this crate is compiled in.
#[must_use]
pub fn source() -> FlakeRef {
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
/// file of `hosts/` in the flake's tree over the declaration tree `infrastructure` references,
/// with every module of locket's `modules/`, and holds locket's base images.
const OUTPUTS: &str = "  outputs = inputs: inputs.locket.lib.outputs inputs;\n";

/// The expression whose attribute `inputs` reads each part's inputs: `inputs` of each part of
/// `modules`, a TOML list below the declaration `infrastructure`, by the part's path. A part that
/// states none states `{ }`.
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
/// `-`. Three are the locket's, `nixpkgs`, `nix-darwin` and `locket`, and a part names each of
/// its own as `inputs.<name>`, which its modules read.
///
/// `FromStr` and `Display` read and write the name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InputName(String);

impl InputName {
    /// The nixpkgs every host builds from.
    pub(crate) const NIXPKGS: &'static str = "nixpkgs";
    /// The nix-darwin that composes the darwin hosts.
    pub(crate) const NIX_DARWIN: &'static str = "nix-darwin";
    /// The locket that evaluates the locket's file, a [`source`].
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

/// The locket's `flake.nix`: its inputs, the locket's first, then the parts', and its outputs.
/// Each input's own input named as a locket input follows the locket's, where the lock shows the
/// input declares it: a locket input may follow those before it, and a part's input every one.
///
/// `Display` writes the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inputs {
    inputs: Vec<Input>,
}

impl Inputs {
    /// Returns the flake of the locket's inputs `locket_inputs`, in their order, and the parts'
    /// inputs `modules`, each by name, with the follows `lock` shows each declares. An input
    /// `lock` lacks follows none.
    fn new(
        locket_inputs: impl IntoIterator<Item = (InputName, FlakeRef)>,
        modules: impl IntoIterator<Item = (InputName, FlakeRef)>,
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
    let Some(bytes) = file::optional(fs_err::read(path))? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| Error::Lock {
            path: path.to_owned(),
            source,
        })
}

/// The locket's flake as nix locked it in a scratch directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Locked {
    /// `flake.nix`.
    pub(crate) flake: String,
    /// `flake.lock`.
    pub(crate) lock: Vec<u8>,
}

impl Locked {
    /// Returns the flake as a directory: `flake.nix` and `flake.lock`.
    pub(crate) fn directory(&self) -> Directory {
        let regular = |contents: &[u8]| FileSystemObject::Regular {
            executable: false,
            contents: contents.to_vec(),
        };
        BTreeMap::from([
            (OsString::from(FLAKE), regular(self.flake.as_bytes())),
            (OsString::from(FLAKE_LOCK), regular(&self.lock)),
        ])
    }
}

/// Returns the path of the lock `declaration` keeps beside its file.
fn kept(declaration: &Locket) -> PathBuf {
    declaration
        .top()
        .join(declaration::lock(declaration.file()))
}

/// Writes `lock` as the lock `declaration` keeps beside its file, where it differs.
///
/// # Errors
///
/// [`Error::Io`] when the kept lock fails to read or write.
pub(crate) fn write_lock(declaration: &Locket, lock: &[u8]) -> Result<()> {
    let kept = kept(declaration);
    if file::optional(fs_err::read(&kept))?.as_deref() != Some(lock) {
        fs_err::write(&kept, lock)?;
    }
    Ok(())
}

/// The list of modules [`INPUTS`] reads, as TOML.
#[derive(serde::Serialize)]
struct Modules<'a> {
    modules: BTreeSet<&'a str>,
}

/// Derives the flake of `locket` for the locket source `source`, writes it in a scratch
/// directory beside a copy of the lock the locket keeps, and has nix lock it there into
/// `flake.lock`, locking again the inputs `update` names.
///
/// The inputs are `[locket]`'s and those stated by the parts the hosts take, read by one
/// evaluation over the declaration on disk; nix drops an input no part states from the lock. An
/// input follows a locket input only where the lock shows it declares one; when the lock shows
/// other follows than the flake it locked, as for a new input, the flake is written and locked
/// again with them. The lock the locket keeps is read and never written.
///
/// # Errors
///
/// [`Error::Part`] when an input's name breaks its grammar, [`Error::Inputs`] when one name is
/// stated with two references, [`Error::Nix`] when a part fails to evaluate or nix fails to lock
/// the flake, as it does for a name `update` holds that is no input, [`Error::Lock`] when
/// the lock fails to parse, and [`Error::Io`] when a file fails to read or write.
async fn lock(declaration: &Locket, source: &FlakeRef, update: &Update) -> Result<Locked> {
    let infrastructure = fs_err::canonicalize(declaration.top())?;
    let modules: BTreeSet<&str> = declaration
        .hosts()
        .flat_map(declaration::Host::modules)
        .map(String::as_str)
        .collect();
    let modules = toml::to_string(&Modules { modules }).expect("a list of paths is TOML");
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
            .chain([Some(named(InputName::LOCKET, source))])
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
            let name: InputName = name.parse().map_err(|source| Error::Part {
                part: module.clone(),
                source: Box::new(source),
            })?;
            let reference = FlakeRef::from(reference);
            if let Some((held, stated)) = declared.get(&name) {
                if *held != reference {
                    return Err(Error::Inputs {
                        input: name.to_string(),
                        held: held.to_string(),
                        stated: stated.clone(),
                        other: reference.to_string(),
                        part: module.clone(),
                    });
                }
                continue;
            }
            declared.insert(name.clone(), (reference.clone(), format!("in `{module}`")));
            modules.insert(name, reference);
        }
    }
    let scratch = tempfile::tempdir()?;
    // The directory's real path: nix refuses a path reference that passes through a symlink, as
    // macOS's temporary directory does.
    let dir = fs_err::canonicalize(scratch.path())?;
    let path = dir.join(FLAKE);
    let lock_path = dir.join(FLAKE_LOCK);
    if let Some(bytes) = file::optional(fs_err::read(kept(declaration)))? {
        fs_err::write(&lock_path, bytes)?;
    }
    let flake = |lock: Option<&LockFile>| {
        Inputs::new(locket_inputs.iter().cloned(), modules.clone(), lock).to_string()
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
    Ok(Locked {
        flake: text,
        lock: fs_err::read(&lock_path)?,
    })
}

/// Locks the locket's flake as [`lock`] does, locking again the inputs `update` names, writes the
/// lock beside the locket's file, and returns each input whose locked revision changed, in the
/// order of their names.
///
/// # Errors
///
/// Each error of [`lock`], and of [`write_lock`].
pub async fn update(
    declaration: &Locket,
    source: &FlakeRef,
    update: &Update,
) -> Result<Vec<Moved>> {
    let before = read_lock(&kept(declaration))?;
    let locked = lock(declaration, source, update).await?;
    write_lock(declaration, &locked.lock)?;
    let after = read_lock(&kept(declaration))?;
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
pub(crate) async fn locked(declaration: &Locket, source: &FlakeRef) -> Result<Locked> {
    lock(declaration, source, &Update::default()).await
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    fn input(name: &str, reference: &str) -> (InputName, FlakeRef) {
        (
            name.parse().expect("an input's name"),
            FlakeRef::from(reference.to_owned()),
        )
    }

    // The flake holds the locket's inputs, then each part's. Where the lock shows an input
    // declares a locket input, a locket input's follows one before it and a part's input's
    // follows any; an input the lock lacks follows none.
    #[test]
    fn flake_follows_the_locket_inputs_each_input_declares() {
        let locket_inputs = [
            input("nixpkgs", "github:NixOS/nixpkgs/nixos-unstable"),
            input("nix-darwin", "github:nix-darwin/nix-darwin"),
            input("locket", "path:/nix/store/x-source?narHash=sha256-A="),
        ];
        let modules = [input("alt", "github:something-in-reality/alt")];
        let lock: LockFile = serde_json::from_str(
            r#"{
              "nodes": {
                "nixpkgs": {},
                "nix-darwin": { "inputs": { "nixpkgs": ["nixpkgs"] } },
                "locket": { "inputs": { "nixpkgs": ["nixpkgs"], "nix-darwin": ["nix-darwin"], "crane": "crane" } },
                "crane": {},
                "alt": { "inputs": { "locket": ["locket"], "systems": "systems" } },
                "systems": {},
                "root": { "inputs": { "nixpkgs": "nixpkgs", "nix-darwin": "nix-darwin", "locket": "locket", "alt": "alt" } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .expect("a lock file");
        let unlocked = Inputs::new(locket_inputs.clone(), modules.clone(), None);
        assert!(unlocked.inputs.iter().all(|input| input.follows.is_empty()));
        let flake = Inputs::new(locket_inputs, modules, Some(&lock));
        expect![[r#"
            # Written by `locket` from the locket's file and the inputs its modules state.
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
              };
              outputs = inputs: inputs.locket.lib.outputs inputs;
            }
        "#]]
        .assert_eq(&flake.to_string());
    }

    // A locket built by nix is of the source the build states; one cargo builds is of its own
    // checkout.
    #[test]
    fn source_is_the_stated_one_or_this_checkout() {
        let stated = "/nix/store/00000000000000000000000000000000-source";
        assert_eq!(source_of(Some(stated)).to_string(), stated);
        let source = source_of(None).to_string();
        let checkout = source.strip_prefix("git+file://").expect("a git checkout");
        let manifest = Path::new(checkout).join("core/build/Cargo.toml");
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
