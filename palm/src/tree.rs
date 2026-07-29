//! The three roots on disk, read for the lock: selections checked against
//! the vocabulary, and `home/`/`root/` trees turned into file placements.
//! Module resolution is not here — Nix walks the pinned tree itself
//! (`nix/route.nix`), because only Nix can resolve `pkgs.<name>`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use protocol::lock::File;
use walkdir::WalkDir;

/// The three root directories, in the order files are placed.
pub const ROOTS: [&str; 3] = ["features", "settings", "users"];

/// The placement trees a selection may carry at any depth.
const TREES: [&str; 2] = ["home", "root"];

/// The suffix that marks a sealed file. It marks the file, never its
/// destination, so it comes off the placed path.
pub const SECRET: &str = "secret";

/// The directory a top-level selection names, or a refusal that names the
/// vocabulary.
pub fn selected(repo: &Path, root: &str, name: &str) -> Result<PathBuf> {
    let dir = repo.join(root).join(name);
    if !dir.is_dir() {
        bail!("`{name}` is not in {root}/ — the top level of a root is its vocabulary");
    }
    Ok(dir)
}

/// Every file the selection places, in walk order. A `home/` tree in
/// `users/<name>` lands on that person; anywhere else it fans to each of
/// `humans`. A `root/` tree lands at the absolute path from `/`. Ownership
/// comes from the tree, never a declaration.
pub fn placed_files(repo: &Path, root: &str, name: &str, humans: &[String]) -> Result<Vec<File>> {
    let unit = selected(repo, root, name)?;
    let mut out = Vec::new();
    for path in files_under(&unit)? {
        let Some((tree, sub)) = tree_of(&unit, &path) else {
            continue;
        };
        let secret = path.extension().is_some_and(|x| x == SECRET);
        let sub = sub
            .strip_suffix(&format!(".{SECRET}"))
            .unwrap_or(&sub)
            .to_string();
        let src = path
            .strip_prefix(repo)
            .expect("walked under the repo")
            .to_string_lossy()
            .into_owned();
        match tree {
            "home" => {
                // A person's own tree lands on them alone; any other home
                // tree fans to every human on the host.
                let person = [name.to_string()];
                let targets: &[String] = if root == "users" { &person } else { humans };
                for user in targets {
                    out.push(home_file(user, src.clone(), &sub, secret));
                }
            }
            // `tree_of` names one of two trees; the other is `root`.
            _ => out.push(root_file(src, &sub, secret)),
        }
    }
    Ok(out)
}

fn home_file(user: &str, src: String, sub: &str, secret: bool) -> File {
    let base = format!("/home/{user}");
    File {
        src,
        dst: format!("{base}/{sub}"),
        owner: user.to_string(),
        group: "users".to_string(),
        dirs: ancestors(sub)
            .into_iter()
            .map(|d| format!("{base}/{d}"))
            .collect(),
        secret,
    }
}

fn root_file(src: String, sub: &str, secret: bool) -> File {
    File {
        src,
        dst: format!("/{sub}"),
        owner: "root".to_string(),
        group: "root".to_string(),
        dirs: ancestors(sub)
            .into_iter()
            .skip(1) // the top-level dir (/etc, /var, …) pre-exists
            .map(|d| format!("/{d}"))
            .collect(),
        secret,
    }
}

/// The placement tree `p` belongs to and its path within it; `None` for
/// files outside any tree (modules, and whatever else a selection carries).
/// Components before the tree are grouping (`git/home/…`), skipped. Pure in
/// the paths, so it answers for a file that does not exist yet.
pub(crate) fn tree_of(unit: &Path, p: &Path) -> Option<(&'static str, String)> {
    let rel = p.strip_prefix(unit).ok()?;
    let mut comps = rel.components();
    let tree = comps
        .by_ref()
        .find_map(|c| TREES.iter().copied().find(|&t| c.as_os_str() == t))?;
    Some((tree, comps.as_path().to_string_lossy().into_owned()))
}

/// Every file below `dir`, sorted per directory — deterministic, so the lock
/// is stable across authorings.
pub fn files_under(dir: &Path) -> Result<Vec<PathBuf>> {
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

/// The proper ancestors of a relative path, shallowest first.
fn ancestors(rel: &str) -> Vec<String> {
    let parts: Vec<&str> = rel.split('/').collect();
    let mut acc = String::new();
    parts[..parts.len().saturating_sub(1)]
        .iter()
        .map(|part| {
            if acc.is_empty() {
                acc = (*part).to_string();
            } else {
                acc = format!("{acc}/{part}");
            }
            acc.clone()
        })
        .collect()
}

/// Copy every file under `src` to `dst`, symlinks kept as symlinks — a NAR
/// distinguishes a link from its target, so a link copied as a file would
/// hash the staged tree away from every tree derived from a rev. `.secret`
/// files travel too: sealed bytes ride the closure like any other file.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    if !src.exists() {
        return Ok(());
    }
    for entry in WalkDir::new(src).sort_by_file_name() {
        let entry = entry.with_context(|| format!("walking {}", src.display()))?;
        if entry.file_type().is_dir() {
            continue;
        }
        let to = dst.join(entry.path().strip_prefix(src).expect("walked under src"));
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        if entry.file_type().is_symlink() {
            let target = std::fs::read_link(entry.path())
                .with_context(|| format!("reading the link {}", entry.path().display()))?;
            std::os::unix::fs::symlink(&target, &to)
                .with_context(|| format!("linking {}", to.display()))?;
        } else {
            std::fs::copy(entry.path(), &to)
                .with_context(|| format!("copying {}", entry.path().display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn a_feature_home_tree_fans_to_every_human() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/shell/zsh/home/.zshrc", "z");
        let files = placed_files(
            repo.path(),
            "features",
            "shell",
            &["ada".into(), "dyl".into()],
        )
        .unwrap();
        let dsts: Vec<&str> = files.iter().map(|f| f.dst.as_str()).collect();
        assert_eq!(dsts, ["/home/ada/.zshrc", "/home/dyl/.zshrc"]);
        assert_eq!(files[0].owner, "ada");
        assert_eq!(files[0].src, "features/shell/zsh/home/.zshrc");
    }

    #[test]
    fn a_user_home_tree_lands_on_that_person_alone() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "users/dyl/home/.config/git/config", "[]");
        let files = placed_files(repo.path(), "users", "dyl", &["ada".into()]).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].dst, "/home/dyl/.config/git/config");
        assert_eq!(
            files[0].dirs,
            ["/home/dyl/.config", "/home/dyl/.config/git"]
        );
    }

    #[test]
    fn a_root_tree_lands_at_the_absolute_path() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "settings/base/root/etc/issue", "hello");
        let files = placed_files(repo.path(), "settings", "base", &[]).unwrap();
        assert_eq!(files[0].dst, "/etc/issue");
        assert_eq!(files[0].owner, "root");
        assert!(files[0].dirs.is_empty(), "/etc pre-exists");
    }

    #[test]
    fn a_secret_is_marked_and_its_suffix_comes_off() {
        let repo = tempfile::tempdir().unwrap();
        write(
            repo.path(),
            "users/dyl/home/.config/gh/hosts.yml.secret",
            "s",
        );
        let files = placed_files(repo.path(), "users", "dyl", &[]).unwrap();
        assert!(files[0].secret);
        assert_eq!(files[0].dst, "/home/dyl/.config/gh/hosts.yml");
        assert_eq!(
            files[0].src, "users/dyl/home/.config/gh/hosts.yml.secret",
            "the sealed bytes keep their name in the tree"
        );
    }

    #[test]
    fn modules_are_not_placements() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/dev/default.nix", "{ }");
        write(repo.path(), "features/dev/git/home/.gitconfig", "[]");
        let files = placed_files(repo.path(), "features", "dev", &["dyl".into()]).unwrap();
        assert_eq!(files.len(), 1, "only the home file placed");
        assert_eq!(files[0].dst, "/home/dyl/.gitconfig");
    }

    #[test]
    fn an_absent_selection_names_the_vocabulary() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("features")).unwrap();
        let err = placed_files(repo.path(), "features", "ghost", &[]).unwrap_err();
        assert!(err.to_string().contains("vocabulary"), "{err}");
    }

    #[test]
    fn copy_tree_keeps_links_and_secrets() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        write(src.path(), "features/a/default.nix", "{ }");
        write(src.path(), "features/a/root/etc/k.secret", "sealed");
        std::os::unix::fs::symlink("default.nix", src.path().join("features/a/link.nix")).unwrap();

        copy_tree(src.path(), dst.path()).unwrap();

        assert!(dst.path().join("features/a/root/etc/k.secret").exists());
        let link = dst.path().join("features/a/link.nix");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    }
}
