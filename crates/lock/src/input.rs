//! A cluster's flake inputs and the `flake.nix` derived from them. `[cluster]` names `nixpkgs`,
//! `nix-darwin` and `belmont` by their keys, and a fragment states its own beside its modules,
//! `inputs.<name> = "<flake reference>";`, which its modules read as `inputs.<name>`. One name
//! holds one reference across the declaration. [`Manifest::flake`] writes `flake.nix` beside
//! `cluster.toml`, holding the inputs alone, and nix locks it into `flake.lock`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use nix::{Expression, FlakeRef};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};
use crate::host::Class;
use crate::manifest::{CLUSTERS, MANIFEST, Manifest};
use crate::tree;

/// The file the cluster's inputs are derived into, beside `cluster.toml`.
pub(crate) const FLAKE: &str = "flake.nix";

/// The file nix locks the cluster's inputs into, beside `flake.nix`.
pub(crate) const FLAKE_LOCK: &str = "flake.lock";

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
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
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
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for InputName {
    type Err = Error;

    /// Parses an input's name.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] for text other than a letter followed by letters, digits, `_` and `-`.
    fn from_str(text: &str) -> Result<Self> {
        let mut characters = text.chars();
        let first = characters.next().is_some_and(|c| c.is_ascii_alphabetic());
        let rest = characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if first && rest {
            Ok(InputName(text.to_owned()))
        } else {
            Err(Error::value(
                "an input's name: a letter, then letters, digits, `_` and `-`",
                text,
            ))
        }
    }
}

impl fmt::Display for InputName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// The inputs [`Manifest::flake`] has nix lock again beside those `flake.lock` lacks, as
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
/// no outputs. Each input's own input named as a cluster input follows the cluster's: each
/// cluster input follows those before it, and each fragment's input follows every one.
///
/// `Display` writes the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Flake {
    inputs: Vec<Input>,
}

impl Flake {
    /// Returns the flake of the cluster inputs `cluster`, in their order, and the fragments'
    /// inputs `fragments`, each by name.
    fn new(
        cluster: impl IntoIterator<Item = (InputName, FlakeRef)>,
        fragments: impl IntoIterator<Item = (InputName, FlakeRef)>,
    ) -> Self {
        let mut inputs = Vec::new();
        let mut followed = Vec::new();
        for (name, reference) in cluster {
            inputs.push(Input {
                name: name.clone(),
                reference,
                follows: followed.clone(),
            });
            followed.push(name);
        }
        inputs.extend(fragments.into_iter().map(|(name, reference)| Input {
            name,
            reference,
            follows: followed.clone(),
        }));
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

/// The list of modules [`INPUTS`] reads, as TOML.
#[derive(serde::Serialize)]
struct Modules<'a> {
    modules: BTreeSet<&'a str>,
}

impl Manifest {
    /// Derives the cluster's `flake.nix` with `belmont` as its belmont, writes it beside
    /// `cluster.toml` when it changed, and has nix lock it into `flake.lock`, locking again the
    /// inputs `update` names; holds both files in the infra directory the declaration is
    /// evaluated from.
    ///
    /// The inputs are `[cluster]`'s and those the fragments the hosts import state, which one
    /// evaluation of nix over the infra directory on disk reads. An input no fragment states any
    /// longer leaves `flake.nix`, and nix drops it from `flake.lock`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when an import fails to walk, an input's name breaks its grammar or one
    /// name is stated with two references, [`Error::Nix`] when a fragment fails to evaluate or
    /// nix fails to lock the flake, as it does for a name `update` holds that is no input, and
    /// [`Error::Io`] when a file fails to read or write.
    pub async fn flake(&mut self, belmont: &FlakeRef, update: &Update) -> Result<()> {
        let walked = self.walk()?;
        let imports = &walked;
        let document = &self.document;
        let modules: BTreeSet<&str> = document
            .hosts
            .iter()
            .flat_map(|(name, declared)| {
                declared.imports(name, Class::from(document.platform(name)))
            })
            .flat_map(move |import| &imports[import].modules)
            .map(String::as_str)
            .collect();
        let modules = toml::to_string(&Modules { modules }).map_err(|error| {
            Error::declared(format!("expected the modules to render as TOML: {error}"))
        })?;
        let stated: BTreeMap<String, BTreeMap<String, String>> = Expression::new(INPUTS)
            .argstr("infra", self.infra.display())
            .arg_from_stdin("modules", modules)
            .value("fragments")
            .await?;

        let cluster = &self.document.cluster;
        let named = |name: &str, reference: &FlakeRef| {
            let name = InputName(name.to_owned());
            (name, reference.clone())
        };
        let cluster: Vec<(InputName, FlakeRef)> =
            [Some(named(InputName::NIXPKGS, &cluster.nixpkgs))]
                .into_iter()
                .chain([cluster
                    .nix_darwin
                    .as_ref()
                    .map(|reference| named(InputName::NIX_DARWIN, reference))])
                .chain([Some(named(InputName::BELMONT, belmont))])
                .flatten()
                .collect();
        let manifest = Path::new(CLUSTERS).join(self.name.as_str()).join(MANIFEST);
        let manifest = manifest.to_string_lossy().into_owned();
        let mut declared: BTreeMap<InputName, (FlakeRef, String)> = cluster
            .iter()
            .map(|(name, reference)| (name.clone(), (reference.clone(), manifest.clone())))
            .collect();
        let mut fragments = BTreeMap::new();
        for (module, stated) in stated {
            for (name, reference) in stated {
                let name: InputName = name
                    .parse()
                    .map_err(|error| Error::declared(format!("infra's `{module}`: {error}")))?;
                let reference = FlakeRef::from(reference);
                if let Some((held, other)) = declared.get(&name) {
                    if *held != reference {
                        return Err(Error::declared(format!(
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
        let text = Flake::new(cluster, fragments).to_string();

        let path = self.dir.join(FLAKE);
        let written = match fs_err::read_to_string(&path) {
            Ok(written) => Some(written),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if written.as_deref() != Some(text.as_str()) {
            fs_err::write(&path, &text)?;
        }
        let reference = path_reference(&self.dir);
        match update {
            Update::Every => reference.update(std::iter::empty::<&str>()).await?,
            Update::Named(names) if names.is_empty() => reference.lock().await?,
            Update::Named(names) => reference.update(names).await?,
        }
        let lock = fs_err::read(self.dir.join(FLAKE_LOCK))?;
        let relative = Path::new(CLUSTERS).join(self.name.as_str());
        tree::write_within(
            &mut self.directory,
            &relative.join(FLAKE),
            text.into_bytes(),
        );
        tree::write_within(&mut self.directory, &relative.join(FLAKE_LOCK), lock);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, reference: &str) -> (InputName, FlakeRef) {
        (
            name.parse().expect("an input's name"),
            FlakeRef::from(reference.to_owned()),
        )
    }

    // The flake holds the cluster's inputs, each following those before it, then each fragment's,
    // following every cluster input.
    #[test]
    fn flake_follows_the_clusters_inputs() {
        let flake = Flake::new(
            [
                input("nixpkgs", "github:NixOS/nixpkgs/nixos-unstable"),
                input("nix-darwin", "github:nix-darwin/nix-darwin"),
                input("belmont", "path:/nix/store/x-source?narHash=sha256-A="),
            ],
            [input("alt", "github:something-in-reality/alt")],
        );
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
      inputs."nixpkgs".follows = "nixpkgs";
      inputs."nix-darwin".follows = "nix-darwin";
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
            assert!(matches!(refusal, Error::Value { .. }), "{refusal}");
        }
    }
}
