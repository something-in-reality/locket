//! `palm push`: the repo's quasi-CI. Refuse a dirty tree, re-author every
//! cluster's lock and cloud config, commit what changed, then push with the
//! repo's sealed credential — freshness is by construction, remote is truth.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use zeroize::Zeroizing;

use crate::Seed;
use crate::converge::deploy;
use crate::lock::resolve;
use crate::seed::secret;

/// The sealed push credential at the repo root: one token, explicit, opened
/// only for the moment of the push. Each request carries exactly one
/// credential — a second token is a second remote, not a second header.
const REMOTE_SECRET: &str = "remote.secret";

pub fn run(seed: &Seed, cluster: &Path) -> Result<()> {
    let (root, _) = resolve::locate(cluster)?;

    // Remote main is truth — every reader fetches refs/heads/main. A push from
    // any other branch would move a ref no one consults, report success, and
    // leave truth untouched. Refuse off-main so the two ends agree.
    let branch = current_branch(&root)?;
    if branch != "main" {
        bail!("push runs from main — remote main is truth (on `{branch}`)");
    }

    // A dirty tree pushes a clean HEAD over an uncommitted lock; git answers
    // "Everything up-to-date" and the stale truth ships. Refuse it first, so
    // the only changes below are the ones this push authors.
    if !porcelain(&root)?.is_empty() {
        bail!("the data repo has uncommitted changes — commit before push");
    }

    // Re-author every cluster with the seed, collecting the exact paths each
    // lock wrote: freshness is a fact this push makes true, not one it proves
    // after.
    let mut authored: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(root.join("clusters")).context("reading clusters/")? {
        let dir = entry?.path();
        if dir.join("cluster.toml").is_file() {
            authored.extend(deploy::lock(seed, &dir)?);
        }
    }
    commit_authored(&root, &authored)?;

    let sealed = std::fs::read(root.join(REMOTE_SECRET)).with_context(|| {
        format!(
            "reading {REMOTE_SECRET} — seal the push token once: \
             palm secret --path {REMOTE_SECRET} --seed <seed>"
        )
    })?;
    let token = secret::open(seed, &sealed).context("opening the push credential")?;
    let token = Zeroizing::new(
        std::str::from_utf8(&token)
            .context("the push credential is not utf-8")?
            .trim()
            .to_string(),
    );

    let url = crate::repo::remote::push_url(&root)?;

    // Exactly one credential, by construction: the empty helper clears the
    // ambient list (system/global helpers would otherwise answer first), the
    // url is https so no ssh agent is consulted, and the token reaches git
    // through the environment, never argv or disk.
    let status = Command::new("git")
        .arg("-C")
        .arg(&root)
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

/// The checked-out branch. A detached HEAD is not main and errors here.
fn current_branch(root: &Path) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .context("running git symbolic-ref")?;
    if !out.status.success() {
        bail!("push runs from main — HEAD is detached, on no branch");
    }
    Ok(String::from_utf8(out.stdout)
        .context("git branch name is not utf-8")?
        .trim()
        .to_string())
}

/// The repo's `git status --porcelain`: empty when the tree is clean.
fn porcelain(root: &Path) -> Result<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain"])
        .output()
        .context("running git status")?;
    if !out.status.success() {
        bail!("git status exited with {}", out.status);
    }
    Ok(out.stdout)
}

/// palm's one auto-commit: exactly the lock and cloud config the re-author
/// wrote — the paths `deploy::lock` returned. Any other path in the porcelain
/// appeared from outside this push (an editor autosave, a concurrent agent,
/// deploy litter) and is refused by name, never committed under the machine's
/// credential. The guarantee is constructive: push commits only what it wrote.
fn commit_authored(root: &Path, authored: &[PathBuf]) -> Result<()> {
    let status = porcelain(root)?;
    let text = std::str::from_utf8(&status).context("git status is not utf-8")?;
    let files: Vec<&str> = text
        .lines()
        .filter_map(|line| line.get(3..).map(str::trim))
        .filter(|p| !p.is_empty())
        .collect();
    if files.is_empty() {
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
    for path in &files {
        if !authored.contains(*path) {
            bail!("unauthored change appeared during push: {path}");
        }
    }
    let added = Command::new("git")
        .arg("-C")
        .arg(root)
        .arg("add")
        .args(&files)
        .status()
        .context("running git add")?;
    if !added.success() {
        bail!("git add exited with {added}");
    }
    let committed = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["commit", "-m", "lock"])
        .status()
        .context("running git commit")?;
    if !committed.success() {
        bail!("git commit exited with {committed}");
    }
    Ok(())
}
