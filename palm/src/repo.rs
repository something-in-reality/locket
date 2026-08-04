//! The data repo's git edge: remote main is truth. `apply` commits exactly
//! what it authored and pushes with the repo's sealed credential; `release`
//! reads the pushed rev and never a working tree.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use builder::repo::github_slug;
use zeroize::Zeroizing;

use crate::secrets;
use crate::seed::Seed;

/// The sealed push credential at the repo root: one token, explicit, opened
/// only for the moment of the push.
const REMOTE_SECRET: &str = "remote.secret";

/// The checked-out branch. A detached HEAD is on no branch and errors here.
pub fn current_branch(root: &Path) -> Result<String> {
    Ok(git(root, &["symbolic-ref", "--short", "HEAD"])
        .context(
            "reading the checked-out branch; a detached HEAD is on no branch — run \
             git checkout main",
        )?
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
/// porcelain appeared from outside the apply (an editor autosave, a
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
            bail!(
                "`{path}` changed during apply and apply did not author it; apply commits only \
                 what it authored — revert or commit it, then run palm apply"
            );
        }
    }
    let files: Vec<&str> = changed.iter().map(String::as_str).collect();
    run(root, &[&["add"][..], &files[..]].concat(), "git add")?;
    run(root, &["commit", "-m", "lock"], "git commit")
}

/// Everything the push needs, verified before the apply does anything it
/// cannot take back: the credential opens, the remote answers, and remote main
/// is an ancestor of what this apply will push. Each is knowable up front, and
/// a push that fails after the cloud leg leaves a live instance on a lock
/// revision nobody else has.
pub fn preflight(seed: &Seed, root: &Path) -> Result<()> {
    token(seed, root)?;
    // No main yet is the repo's first push, which creates it.
    let Some(rev) = remote_main(root)? else {
        return Ok(());
    };
    if !holds(root, &rev)? {
        bail!(
            "remote main is {} and this checkout does not hold that commit; apply pushes HEAD \
             to main — run git fetch, merge it, then run palm apply",
            short(&rev)
        );
    }
    if !ancestor(root, &rev)? {
        bail!(
            "remote main {} is not an ancestor of HEAD; apply pushes HEAD to main and remote \
             main is truth — merge it, then run palm apply",
            short(&rev)
        );
    }
    Ok(())
}

/// The repo's push credential, opened.
fn token(seed: &Seed, root: &Path) -> Result<Zeroizing<String>> {
    let sealed = std::fs::read(root.join(REMOTE_SECRET)).with_context(|| {
        format!(
            "reading {REMOTE_SECRET} — seal the push token once: \
             palm secret --path {REMOTE_SECRET} --cluster <cluster> --seed <seed>"
        )
    })?;
    let token = secrets::open(seed, &sealed).context("opening the push credential")?;
    Ok(Zeroizing::new(
        std::str::from_utf8(&token)
            .context("the push credential is not utf-8")?
            .trim()
            .to_string(),
    ))
}

/// Whether this checkout holds `rev` as a commit — what makes the ancestry
/// below a question the local repo can answer. A missing rev is an ordinary
/// `false` here; `preflight` states the diagnostic.
fn holds(root: &Path, rev: &str) -> Result<bool> {
    asked(root, &["cat-file", "-e", &format!("{rev}^{{commit}}")])
}

/// Whether `rev` is an ancestor of HEAD: a push of HEAD to main fast-forwards
/// exactly when it is.
fn ancestor(root: &Path, rev: &str) -> Result<bool> {
    asked(root, &["merge-base", "--is-ancestor", rev, "HEAD"])
}

/// A git question whose answer is its exit status.
fn asked(root: &Path, args: &[&str]) -> Result<bool> {
    Ok(Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .with_context(|| format!("running git {}", args.join(" ")))?
        .success())
}

/// Push HEAD to remote main with the repo's sealed credential. Exactly one
/// credential, by construction: the empty helper clears the ambient list,
/// the url is https so no ssh agent is consulted, and the token reaches git
/// through the environment, never argv or disk.
pub fn push(seed: &Seed, root: &Path) -> Result<()> {
    let token = token(seed, root)?;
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
    remote_main(root)?.context(
        "the remote holds no main branch; release publishes remote main's revision — \
         run palm apply to push it",
    )
}

/// Remote main as the remote reports it, `None` when the remote holds no main
/// yet — the state before a repo's first push. An unreadable remote is an
/// error rather than an absent main: reachability is what the push needs.
fn remote_main(root: &Path) -> Result<Option<String>> {
    let remote = remote(root)?;
    let ls = git(root, &["ls-remote", &remote, "refs/heads/main"])?;
    Ok(ls.split_whitespace().next().map(str::to_owned))
}

pub use builder::repo::short;

/// The one remote's url — what release compares against the lock's declared
/// `repo`, so a fact never names a rev the builder would fetch from
/// somewhere else.
pub fn remote_url(root: &Path) -> Result<String> {
    let remote = remote(root)?;
    Ok(git(root, &["remote", "get-url", &remote])?
        .trim()
        .to_string())
}

/// Fetch `rev` of the repo's remote to the store — the tree `release` acts
/// on, so every published fact corresponds to a pushed rev and the working
/// tree is never a source. The fetch itself is the builder's: the daemon's
/// build task performs the same one from the declared remote.
pub fn fetch_rev(root: &Path, rev: &str) -> Result<PathBuf> {
    let remote = remote(root)?;
    let url = git(root, &["remote", "get-url", &remote])?;
    builder::repo::fetch(url.trim(), rev)
}

/// Remote is truth, so a data repo has exactly one — no choice of truths.
fn remote(root: &Path) -> Result<String> {
    let out = git(root, &["remote"])?;
    let remotes: Vec<&str> = out.split_whitespace().collect();
    match remotes[..] {
        [remote] => Ok(remote.to_string()),
        _ => bail!(
            "the data repo has {} remotes {remotes:?}; palm pushes to exactly one — add or \
             remove remotes with git remote, then run palm apply",
            remotes.len()
        ),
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
