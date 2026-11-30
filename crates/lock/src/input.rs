//! [`Inputs`]: every flake input a declaration names. `[cluster]` names `nixpkgs`, `nix-darwin`
//! and `belmont` by their keys, and a fragment states its own beside its modules,
//! `inputs.<name> = "<flake reference>";`, which its modules read as `inputs.<name>`. One name
//! holds one reference across the declaration.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use nix::{Expression, FlakeRef};

use crate::error::{Error, Result};
use crate::manifest::{MANIFEST, Manifest};
use crate::resolution::InputName;
use crate::tree::Imports;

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

/// Every input a declaration names, each with its reference and where it is stated, and the
/// inputs each fragment states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inputs {
    /// Each input by name: its reference, and the infra-relative file that first states it.
    pub(crate) declared: BTreeMap<InputName, (FlakeRef, String)>,
    /// The inputs each fragment states, by the fragment's infra-relative path.
    pub(crate) fragments: BTreeMap<String, BTreeSet<InputName>>,
}

impl Inputs {
    /// Returns the inputs the fragments `modules` state, together, in the order of their names.
    pub(crate) fn of<'a>(
        &'a self,
        modules: impl IntoIterator<Item = &'a String>,
    ) -> BTreeSet<&'a InputName> {
        let stated = modules
            .into_iter()
            .filter_map(|module| self.fragments.get(module));
        stated.flatten().collect()
    }

    /// Adds the input `name` of `reference`, stated in `source`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when another file states `name` with another reference.
    fn insert(&mut self, name: InputName, reference: FlakeRef, source: &str) -> Result<()> {
        if let Some((held, other)) = self.declared.get(&name) {
            if *held != reference {
                return Err(Error::declared(format!(
                    "expected one reference for the input `{name}`, found `{held}` in `{other}` \
                     and `{reference}` in `{source}`"
                )));
            }
            return Ok(());
        }
        self.declared.insert(name, (reference, source.to_owned()));
        Ok(())
    }
}

/// The list of modules [`INPUTS`] reads, as TOML.
#[derive(serde::Serialize)]
struct Modules<'a> {
    modules: BTreeSet<&'a str>,
}

impl Manifest {
    /// Returns every input the declaration names: `[cluster]`'s, and those the fragments the
    /// walked `imports` hold state, each fragment's read by one evaluation of nix over the infra
    /// directory on disk.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when a fragment fails to evaluate, and [`Error::Declared`] when an input's
    /// name breaks its grammar or one name is stated with two references.
    pub(crate) async fn inputs(&self, imports: &Imports) -> Result<Inputs> {
        let mut inputs = Inputs {
            declared: BTreeMap::new(),
            fragments: BTreeMap::new(),
        };
        let manifest = Path::new(crate::manifest::CLUSTERS)
            .join(self.name.as_str())
            .join(MANIFEST);
        let manifest = manifest.to_string_lossy();
        for (name, reference) in self.document.inputs() {
            inputs.insert(name, reference, &manifest)?;
        }
        let modules = Modules {
            modules: imports.modules(),
        };
        let modules = toml::to_string(&modules).map_err(|error| {
            Error::declared(format!("expected the modules to render as TOML: {error}"))
        })?;
        let stated: BTreeMap<String, BTreeMap<String, String>> = Expression::new(INPUTS)
            .argstr("infra", self.infra.display())
            .arg_from_stdin("modules", modules)
            .value("fragments")
            .await?;
        for (module, stated) in stated {
            let mut names = BTreeSet::new();
            for (name, reference) in stated {
                let name: InputName = name
                    .parse()
                    .map_err(|error| Error::declared(format!("infra's `{module}`: {error}")))?;
                inputs.insert(name.clone(), FlakeRef::from(reference), &module)?;
                names.insert(name);
            }
            inputs.fragments.insert(module, names);
        }
        Ok(inputs)
    }
}
