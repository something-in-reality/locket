//! The app manifest (`app.toml`): the one authored source of an app's irreducible facts —
//! topics consumed and produced, its database role, its supersession authority. Everything
//! downstream derives from it: generated topic constants, the harness's grants, the lock's.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub consume: Vec<String>,
    #[serde(default)]
    pub produce: Vec<String>,
    pub database: Option<Role>,
    /// Topics this app may compact. Authority, not behavior — nothing reads it until the
    /// object host lands.
    #[serde(default)]
    pub supersede: Vec<String>,
}

/// The database role noun `connection.open` accepts. One role per app: write apps are
/// purpose-built, readers never carry write logic.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Read,
    Write,
}

impl Role {
    pub fn noun(self) -> &'static str {
        match self {
            Role::Read => "read",
            Role::Write => "write",
        }
    }
}

impl Manifest {
    /// Read `app.toml` from the app repo root.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("app.toml");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading manifest {}", path.display()))?;
        let manifest: Manifest =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if manifest.consume.is_empty() {
            bail!(
                "{}: an app is a function of the log; `consume` names at least one topic",
                path.display()
            );
        }
        Ok(manifest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_full_shape() {
        let m: Manifest = toml::from_str(
            r#"
            name = "example"
            consume = ["readings"]
            produce = ["totals"]
            database = "write"
            "#,
        )
        .unwrap();
        assert_eq!(m.name, "example");
        assert_eq!(m.database, Some(Role::Write));
        assert!(m.supersede.is_empty());
    }

    #[test]
    fn database_is_a_role_noun() {
        assert!(
            toml::from_str::<Manifest>(
                r#"
                name = "x"
                consume = ["t"]
                database = "postgres://db:5432"
                "#,
            )
            .is_err()
        );
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(toml::from_str::<Manifest>("name = \"x\"\nhosts = [\"a\"]").is_err());
    }
}
