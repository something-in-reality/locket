//! Filesystem walking primitives: the feature tree into paths.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::lock::manifest::Subpath;

pub(super) fn nix_modules(dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(walk(dir)?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "nix"))
        .filter(|p| tree_of(dir, p).is_none())
        .collect())
}

const TREES: [&str; 2] = ["home", "root"];

/// The placement tree `p` belongs to and its relative path within it; `None`
/// for non-placement files. Skips components before the tree, so features can
/// group modules (`git/home/`, `nix/root/`) without shadowing it.
pub(super) fn tree_of(unit: &Path, p: &Path) -> Option<(&'static str, String)> {
    let rel = p.strip_prefix(unit).ok()?;
    let mut comps = rel.components();
    let tree = comps
        .by_ref()
        .find_map(|c| TREES.iter().copied().find(|&t| c.as_os_str() == t))?;
    Some((tree, comps.as_path().to_string_lossy().into_owned()))
}

/// Every file under a tree, in deterministic order (sorted per directory) — the
/// module and placement enumerations are built on it.
pub(super) fn walk(dir: &Path) -> Result<Vec<PathBuf>> {
    WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| match e {
            Ok(e) if e.file_type().is_file() => Some(Ok(e.into_path())),
            Ok(_) => None,
            Err(e) => Some(Err(
                anyhow::Error::new(e).context(format!("walking {}", dir.display()))
            )),
        })
        .collect()
}

pub(super) fn rel(root: &Path, p: &Path) -> Result<String> {
    Ok(p.strip_prefix(root)
        .with_context(|| format!("{} lies outside the repo", p.display()))?
        .to_string_lossy()
        .into_owned())
}

pub(super) fn subpath(root: &Path, p: &Path) -> Result<Subpath> {
    Subpath::try_from(rel(root, p)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_of_reads_the_tree_and_subpath() {
        let unit = Path::new("/home/dyl/infra/features/dev/claude-code");
        let p = unit.join("home/.claude/CLAUDE.md");
        assert_eq!(
            tree_of(unit, &p),
            Some(("home", ".claude/CLAUDE.md".to_string()))
        );
    }

    #[test]
    fn tree_of_is_none_outside_any_tree() {
        let unit = Path::new("/home/dyl/infra/features/dev/zsh");
        assert!(tree_of(unit, &unit.join("default.nix")).is_none());
    }

    #[test]
    fn root_tree_reads_the_path_after_the_component() {
        let unit = Path::new("/home/dyl/infra/features/nix");
        let p = unit.join("root/run/secrets/nix-access-tokens.secret");
        assert_eq!(
            tree_of(unit, &p),
            Some(("root", "run/secrets/nix-access-tokens.secret".to_string()))
        );
    }

    #[test]
    fn a_tree_is_found_below_grouping_dirs() {
        let unit = Path::new("/r/features/dev");
        assert_eq!(
            tree_of(unit, &unit.join("git/home/.config/git/config")),
            Some(("home", ".config/git/config".to_string()))
        );
        assert_eq!(
            tree_of(unit, &unit.join("nix/root/run/secrets/x.secret")),
            Some(("root", "run/secrets/x.secret".to_string()))
        );
    }

    #[test]
    fn the_outermost_tree_wins() {
        let unit = Path::new("/r/features/dev");
        let p = unit.join("home/.config/root/keymap.json");
        assert_eq!(
            tree_of(unit, &p),
            Some(("home", ".config/root/keymap.json".to_string()))
        );
    }
}
