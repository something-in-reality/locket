//! The data repo's git edge: remote main is truth. `apply` commits exactly
//! what it authored and pushes with the repo's sealed credential; `release`
//! reads the pushed rev and never a working tree.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use zeroize::Zeroizing;

use crate::secrets;
use crate::seed::Seed;

/// The sealed push credential at the repo root: one token, explicit, opened
/// only for the moment of the push.
const REMOTE_SECRET: &str = "remote.secret";

/// The checked-out branch. A detached HEAD is on no branch and errors here.
pub fn current_branch(root: &Path) -> Result<String> {
    Ok(git(root, &["symbolic-ref", "--short", "HEAD"])
        .context("reading the branch — is HEAD detached?")?
        .trim()
        .to_string())
}

/// The repo's `git status --porcelain` paths: empty when the tree is clean.
pub fn changed_paths(root: &Path) -> Result<Vec<String>> {
    Ok(git(root, &["status", "--porcelain"])?
        .lines()
        .filter_map(|line| line.get(3..).map(str::trim))
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Commit exactly `authored` — palm's one auto-commit. Any other path in the
/// porcelain appeared from outside this ceremony (an editor autosave, a
/// concurrent agent) and is refused by name, never committed under the
/// machine's credential.
pub fn commit_authored(root: &Path, authored: &[PathBuf]) -> Result<()> {
    let changed = changed_paths(root)?;
    if changed.is_empty() {
        return Ok(());
    }
    let authored: BTreeSet<String> = authored
        .iter()
        .map(|p| {
            p.strip_prefix(root)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    for path in &changed {
        if !authored.contains(path) {
            bail!("unauthored change appeared during apply: {path}");
        }
    }
    let files: Vec<&str> = changed.iter().map(String::as_str).collect();
    run(root, &[&["add"][..], &files[..]].concat(), "git add")?;
    run(root, &["commit", "-m", "lock"], "git commit")
}

/// Push HEAD to remote main with the repo's sealed credential. Exactly one
/// credential, by construction: the empty helper clears the ambient list,
/// the url is https so no ssh agent is consulted, and the token reaches git
/// through the environment, never argv or disk.
pub fn push(seed: &Seed, root: &Path) -> Result<()> {
    let sealed = std::fs::read(root.join(REMOTE_SECRET)).with_context(|| {
        format!(
            "reading {REMOTE_SECRET} — seal the push token once: \
             palm secret --path {REMOTE_SECRET} --cluster <cluster> --seed <seed>"
        )
    })?;
    let token = secrets::open(seed, &sealed).context("opening the push credential")?;
    let token = Zeroizing::new(
        std::str::from_utf8(&token)
            .context("the push credential is not utf-8")?
            .trim()
            .to_string(),
    );
    let url = push_url(root)?;
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "credential.helper=!f() { echo username=x-access-token; \
             echo \"password=$PALM_PUSH_TOKEN\"; }; f",
            "push",
            &url,
            "HEAD:refs/heads/main",
        ])
        .env("PALM_PUSH_TOKEN", token.as_str())
        .status()
        .context("running git push")?;
    if !status.success() {
        bail!("git push exited with {status}");
    }
    println!("pushed → {url} — remote is truth");
    Ok(())
}

/// Remote main's revision — what `release` publishes.
pub fn remote_main_rev(root: &Path) -> Result<String> {
    let remote = remote(root)?;
    let ls = git(root, &["ls-remote", &remote, "refs/heads/main"])?;
    Ok(ls
        .split_whitespace()
        .next()
        .context("the remote has no main branch")?
        .to_string())
}

/// The rev's short form for the product line.
pub fn short(rev: &str) -> &str {
    rev.get(..7).unwrap_or(rev)
}

/// Fetch `rev` of the repo's remote to the store — the tree `release` acts
/// on, so every published fact corresponds to a pushed rev and the working
/// tree is never a source.
pub fn fetch_rev(root: &Path, rev: &str) -> Result<PathBuf> {
    let remote = remote(root)?;
    let url = git(root, &["remote", "get-url", &remote])?;
    let flake = format!("github:{}", github_slug(url.trim())?);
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
fn remote(root: &Path) -> Result<String> {
    let out = git(root, &["remote"])?;
    let remotes: Vec<&str> = out.split_whitespace().collect();
    match remotes[..] {
        [remote] => Ok(remote.to_string()),
        _ => bail!("a data repo has exactly one remote — found {remotes:?}"),
    }
}

/// The url push writes to: https derived from the remote's slug, never the
/// remote's own transport — the sealed token is the repo's one push
/// credential, and it rides https by construction.
fn push_url(root: &Path) -> Result<String> {
    let remote = remote(root)?;
    let url = git(root, &["remote", "get-url", &remote])?;
    Ok(format!(
        "https://github.com/{}.git",
        github_slug(url.trim())?
    ))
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

fn run(root: &Path, args: &[&str], what: &str) -> Result<()> {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::github_slug;

    #[test]
    fn the_slug_drops_transport_and_suffix() {
        for url in [
            "git@github.com:012-dev/infra.git",
            "https://github.com/012-dev/infra",
            "https://github.com/012-dev/infra.git",
        ] {
            assert_eq!(github_slug(url).unwrap(), "012-dev/infra");
        }
        assert!(github_slug("https://gitlab.com/012-dev/infra.git").is_err());
    }
}
