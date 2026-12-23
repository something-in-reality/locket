use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use manifest::Definition;
use schema::Name;
use schema::declaration::{self, WASM};

/// The components that the command is installed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub components: PathBuf,
}

impl Release {
    fn each(&self) -> Result<Vec<(Name, PathBuf)>> {
        let listed = std::fs::read_dir(&self.components)
            .with_context(|| format!("failed to read `{}`", self.components.display()))?;
        let mut each = Vec::new();
        for entry in listed {
            let directory = entry
                .with_context(|| format!("failed to read `{}`", self.components.display()))?
                .path();
            if !directory.join(WASM).is_file() {
                continue;
            }
            let file = directory.file_name().unwrap_or_default().to_string_lossy();
            let name = file
                .parse()
                .with_context(|| format!("invalid component name `{}`", directory.display()))?;
            each.push((name, directory));
        }
        each.sort();
        Ok(each)
    }

    pub(crate) fn format(&self) -> u32 {
        declaration::format(&self.components)
    }

    pub fn definitions(&self) -> Result<BTreeMap<Name, Definition>> {
        let mut definitions = BTreeMap::new();
        for (name, directory) in self.each()? {
            let definition = Definition::read(&directory)
                .with_context(|| format!("invalid component `{}`", directory.display()))?;
            definitions.insert(name, definition);
        }
        Ok(definitions)
    }
}
