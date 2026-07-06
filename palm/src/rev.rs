//! The pushed rev: a deploy builds what is pushed, by construction. Preflight
//! refuses a dirty or unpushed worktree; `pushed` fetches the rev to the store
//! as the build root.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::effects;
use crate::resolve::Resolved;

/// The build root: the pushed rev in the store, the lock committed inside it,
/// and the rev itself.
pub struct Pushed {
    pub root: PathBuf,
    pub lock: PathBuf,
    pub rev: String,
}

/// Preflight, pin, and prefetch the pushed rev. Refuses a dirty or unpushed
/// worktree, or a lock that no longer matches the freshly-resolved one — a
/// deploy evaluates what is pushed, never the working tree.
pub fn pushed(resolved: &mut Resolved) -> Result<Pushed> {
    let rev = preflight(&resolved.root)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    let root = prefetch(&resolved.root, &rev)?;
    let lock = root.join(
        resolved
            .path
            .strip_prefix(&resolved.root)
            .context("lock path lies outside the repo root")?,
    );
    let committed = std::fs::read_to_string(&lock)
        .with_context(|| format!("reading the committed lock {}", lock.display()))?;
    if committed != resolved.rendered {
        bail!("lock is stale — run `palm lock`, commit, `palm push`");
    }
    Ok(Pushed { root, lock, rev })
}

/// The rev's short form for the product line.
pub fn short(rev: &str) -> &str {
    rev.get(..7).unwrap_or(rev)
}

/// A clean worktree whose HEAD is the pushed `main`, returning that rev.
fn preflight(root: &Path) -> Result<String> {
    let remote = remote(root)?;
    if !git(root, &["status", "--porcelain"])?.trim().is_empty() {
        bail!("worktree is dirty — commit and `palm push` first");
    }
    let head = git(root, &["rev-parse", "HEAD"])?.trim().to_string();
    let ls = git(root, &["ls-remote", &remote, "refs/heads/main"])?;
    if ls.split_whitespace().next() != Some(head.as_str()) {
        bail!("HEAD is not pushed — run `palm push`");
    }
    Ok(head)
}

/// Fetch `rev` of the repo's remote to the store, returning its path.
fn prefetch(root: &Path, rev: &str) -> Result<PathBuf> {
    let url = git(root, &["remote", "get-url", &remote(root)?])?;
    let flake = github_flake(url.trim())?;
    let out = Command::new("nix")
        .args(["flake", "prefetch", "--json"])
        .arg(format!("{flake}?rev={rev}"))
        .stderr(Stdio::inherit())
        .output()
        .context("running nix flake prefetch")?;
    if !out.status.success() {
        bail!("nix flake prefetch exited with {}", out.status);
    }
    let json: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("parsing nix flake prefetch output")?;
    let path = json["storePath"]
        .as_str()
        .context("nix flake prefetch reported no storePath")?;
    Ok(PathBuf::from(path))
}

// Remote is truth, so a data repo has exactly one — no choice of truths.
fn remote(root: &Path) -> Result<String> {
    let out = git(root, &["remote"])?;
    let remotes: Vec<&str> = out.split_whitespace().collect();
    match remotes[..] {
        [remote] => Ok(remote.to_string()),
        _ => bail!("a data repo has exactly one remote — found {remotes:?}"),
    }
}

/// `https://github.com/OWNER/REPO(.git)` or `git@github.com:OWNER/REPO(.git)`
/// → the `github:OWNER/REPO` flake ref nix resolves.
fn github_flake(url: &str) -> Result<String> {
    let slug = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .with_context(|| format!("{url} is not a github remote"))?;
    let slug = slug.strip_suffix(".git").unwrap_or(slug);
    Ok(format!("github:{slug}"))
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!("git {} exited with {}", args.join(" "), out.status);
    }
    String::from_utf8(out.stdout).context("git output is not utf-8")
}

#[cfg(test)]
mod tests {
    use super::github_flake;

    #[test]
    fn github_flake_from_https_and_ssh() {
        assert_eq!(
            github_flake("https://github.com/012-dev/infra.git").unwrap(),
            "github:012-dev/infra"
        );
        assert_eq!(
            github_flake("https://github.com/012-dev/infra").unwrap(),
            "github:012-dev/infra"
        );
        assert_eq!(
            github_flake("git@github.com:012-dev/infra.git").unwrap(),
            "github:012-dev/infra"
        );
        assert!(github_flake("https://gitlab.com/012-dev/infra.git").is_err());
    }
}
