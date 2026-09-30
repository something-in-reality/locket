//! The nix edge: the expressions build ships, materialised where nix reads
//! them, and the belmont a composition evaluates from. The runs themselves are
//! `belmont-nix`'s.

use std::path::{Path, PathBuf};

use belmont_nix::FlakeRef;
use serde::Serialize;

use crate::error::Result;

/// The expressions, embedded in the binary.
///
/// They import one another by relative path, so an invocation writes them out
/// together.
const EXPRESSIONS: [(&str, &str); 5] = [
    ("boot.nix", include_str!("../nix/boot.nix")),
    ("compose.nix", include_str!("../nix/compose.nix")),
    ("generic.nix", include_str!("../nix/generic.nix")),
    ("pool.nix", include_str!("../nix/pool.nix")),
    ("route.nix", include_str!("../nix/route.nix")),
];

/// The expressions on disk, for the length of one invocation.
pub(crate) struct Expressions(tempfile::TempDir);

impl Expressions {
    /// Writes the embedded expressions out.
    pub(crate) fn open() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        for (name, source) in EXPRESSIONS {
            fs_err::write(dir.path().join(name), source)?;
        }
        Ok(Expressions(dir))
    }

    /// Returns the path an expression is imported by.
    pub(crate) fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Writes `args` beside the expressions and returns the path they read
    /// it from.
    ///
    /// Every argument travels in this one document rather than as
    /// interpolated text, so nothing an argument holds can be read as nix
    /// syntax. The document has a Rust type, so the keys the expression reads
    /// are the fields of one struct.
    pub(crate) fn document(&self, name: &str, args: &impl Serialize) -> Result<PathBuf> {
        let path = self.at(name);
        let json = serde_json::to_vec(args)?;
        fs_err::write(&path, json)?;
        Ok(path)
    }
}

/// Returns the belmont a composition evaluates from: the one spelling of the
/// reference in the workspace, with no revision held.
///
/// A builder host is handed this, so the generation it builds pins the
/// belmont its own lock declares rather than the one that built its daemon.
/// `BELMONT_FLAKE` is the flake ref this binary was built with: a release
/// build pins it at compile time and a builder host carries it in the
/// daemon's environment. Absent, the workspace answers as a git flake, so a
/// development build composes from the tree it was compiled in and the source
/// filter is git's.
pub(crate) fn source() -> FlakeRef {
    match option_env!("BELMONT_FLAKE")
        .map(str::to_owned)
        .or_else(|| std::env::var("BELMONT_FLAKE").ok())
    {
        // A bare path is a flake ref under the `path:` scheme; anything else
        // is already one.
        Some(flake) if flake.starts_with('/') => format!("path:{flake}"),
        Some(flake) => flake,
        None => {
            let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(2)
                .expect("the build crate sits at crates/build in the workspace root");
            format!("git+file://{}", workspace.display())
        }
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_travel_in_the_binary() {
        let expressions = Expressions::open().unwrap();
        for (name, source) in EXPRESSIONS {
            assert_eq!(
                fs_err::read_to_string(expressions.at(name)).unwrap(),
                source
            );
        }
        assert!(expressions.at("compose.nix").is_file());
    }

    #[test]
    fn belmont_source_is_a_flake_ref() {
        let flake = source().to_string();
        assert!(
            flake.starts_with("path:/") || flake.starts_with("git+file://") || flake.contains(':'),
            "{flake}"
        );
    }
}
