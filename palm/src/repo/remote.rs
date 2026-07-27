//! The remote main: the plane builds what is pushed, by construction. The
//! local clone is a pointer — remote url, cluster name, tofu state — never a
//! source of bytes; `fetch` brings the pushed rev to the store as the build
//! root.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::lock::resolve;

pub struct Source {
    /// The pushed rev's tree in the store — the build root.
    pub root: PathBuf,
    /// `clusters/<name>` inside it — what resolve reads.
    pub cluster: PathBuf,
    /// The local repo root: tofu state and rendered cloud config live here.
    pub local: PathBuf,
    /// The remote url — rides a Build so the builder fetches the same truth.
    pub url: String,
    pub rev: String,
}

/// Fetch the remote main of the data repo the local clone points at.
pub fn fetch(cluster: &Path) -> Result<Source> {
    let (local, name) = resolve::locate(cluster)?;
    fetch_from(local, &name)
}

/// The pushed tree alone, for a verb that names no cluster: the generic image
/// is one architecture's, not one cluster's, so the repo is the one palm
/// stands in — git's own answer for where that is.
pub fn fetch_tree_here() -> Result<PathBuf> {
    let cwd = std::env::current_dir().context("reading the working directory")?;
    let local = PathBuf::from(git(&cwd, &["rev-parse", "--show-toplevel"])?.trim());
    if !local.join("clusters").is_dir() {
        bail!(
            "{} holds no clusters/ — palm stands outside a data repo",
            local.display()
        );
    }
    Ok(fetch_from(local, "")?.root)
}

fn fetch_from(local: PathBuf, name: &str) -> Result<Source> {
    let remote = remote(&local)?;
    let url = git(&local, &["remote", "get-url", &remote])?;
    let ls = git(&local, &["ls-remote", &remote, "refs/heads/main"])?;
    let rev = ls
        .split_whitespace()
        .next()
        .context("the remote has no main branch")?
        .to_string();
    let root = prefetch(url.trim(), &rev)?;
    Ok(Source {
        cluster: root.join("clusters").join(name),
        root,
        local,
        url: url.trim().to_string(),
        rev,
    })
}

/// The rev's short form for the product line.
pub fn short(rev: &str) -> &str {
    rev.get(..7).unwrap_or(rev)
}

/// Fetch `rev` of the remote to the store, returning its path.
pub fn prefetch(url: &str, rev: &str) -> Result<PathBuf> {
    let flake = github_flake(url)?;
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

/// Remote is truth, so a data repo has exactly one — no choice of truths.
pub(crate) fn remote(root: &Path) -> Result<String> {
    let out = git(root, &["remote"])?;
    let remotes: Vec<&str> = out.split_whitespace().collect();
    match remotes[..] {
        [remote] => Ok(remote.to_string()),
        _ => bail!("a data repo has exactly one remote — found {remotes:?}"),
    }
}

/// The url push writes to: https derived from the remote's slug, never the
/// remote's own transport — the sealed token is the repo's one push
/// credential, and it rides https by construction. An ssh remote would push
/// as whatever the ambient agent holds, not as the repo.
pub(crate) fn push_url(root: &Path) -> Result<String> {
    let remote = remote(root)?;
    let url = git(root, &["remote", "get-url", &remote])?;
    Ok(format!(
        "https://github.com/{}.git",
        github_slug(url.trim())?
    ))
}

/// `https://github.com/OWNER/REPO(.git)` or `git@github.com:OWNER/REPO(.git)`
/// → the `github:OWNER/REPO` flake ref nix resolves.
fn github_flake(url: &str) -> Result<String> {
    Ok(format!("github:{}", github_slug(url)?))
}

/// The `OWNER/REPO` slug of a github remote url, either transport.
fn github_slug(url: &str) -> Result<&str> {
    let slug = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .with_context(|| format!("{url} is not a github remote"))?;
    Ok(slug.strip_suffix(".git").unwrap_or(slug))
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

    #[test]
    fn the_slug_drops_transport_and_suffix() {
        for url in [
            "git@github.com:012-dev/infra.git",
            "https://github.com/012-dev/infra",
        ] {
            assert_eq!(super::github_slug(url).unwrap(), "012-dev/infra");
        }
    }
}
