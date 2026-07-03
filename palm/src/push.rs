//! `palm push`: the repo's quasi-CI. Prove the lock fresh, validate every
//! cluster, and push with the repo's own sealed credential — remote is truth,
//! so truth validates on the way there. No forge runner, ever.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use zeroize::Zeroizing;

use crate::identity::Seed;
use crate::{effects, resolve, secret};

/// The sealed push credential at the repo root: one token, explicit, opened
/// only for the moment of the push. Each request carries exactly one
/// credential — a second token is a second remote, not a second header.
const REMOTE_SECRET: &str = "remote.secret";

pub fn run(seed: &Seed, cluster: &Path) -> Result<()> {
    let mut resolved = resolve::resolve(seed, cluster)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    if resolved.changed {
        bail!("cluster.lock is stale — `palm lock`, commit, then push");
    }
    let root = resolved.root.clone();

    // Every cluster in the repo validates seedlessly, as the hook would.
    for entry in std::fs::read_dir(root.join("clusters")).context("reading clusters/")? {
        let dir = entry?.path();
        if dir.join("cluster.toml").is_file() {
            resolve::check(&dir)?;
        }
    }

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

    // Remote is truth, so a data repo has exactly one — no upstream config,
    // no choice of truths.
    let remotes = Command::new("git")
        .arg("-C")
        .arg(&root)
        .arg("remote")
        .output()
        .context("running git remote")?;
    if !remotes.status.success() {
        bail!("git remote exited with {}", remotes.status);
    }
    let remotes = String::from_utf8(remotes.stdout).context("git remote output")?;
    let remotes: Vec<&str> = remotes.split_whitespace().collect();
    let [remote] = remotes[..] else {
        bail!("a data repo has exactly one remote — found {remotes:?}");
    };

    // The token reaches git through the environment, never argv or disk.
    let status = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args([
            "-c",
            "credential.helper=!f() { echo username=x-access-token; \
             echo \"password=$PALM_PUSH_TOKEN\"; }; f",
            "push",
            remote,
            "HEAD",
        ])
        .env("PALM_PUSH_TOKEN", token.as_str())
        .status()
        .context("running git push")?;
    if !status.success() {
        bail!("git push exited with {status}");
    }
    println!("pushed → {remote} — remote is truth");
    Ok(())
}
