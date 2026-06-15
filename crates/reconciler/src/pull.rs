//! The reconciler's data source: a local checkout of the cluster-data git
//! remote, fetched and fast-forwarded each tick. The remote is the source of
//! truth; the reconciler pulls, it never pushes. Generated files (world.json,
//! sealed blobs) are committed upstream by the operator's break-glass pass
//! before the push — the daemon builds and deploys what it pulls.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// A local checkout tracking one branch of a remote data repo.
pub struct Source {
    dir: PathBuf,
    branch: String,
}

impl Source {
    /// Ensures a checkout of `remote` at `dir` tracking `branch`: clones on
    /// first use, adopts an existing checkout otherwise.
    pub fn ensure(remote: &str, branch: &str, dir: &Path) -> Result<Self> {
        if !dir.join(".git").is_dir() {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            run(
                Command::new("git")
                    .args(["clone", "--branch", branch, remote])
                    .arg(dir),
                "git clone",
            )?;
        }
        Ok(Source {
            dir: dir.to_path_buf(),
            branch: branch.to_string(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Fetches the tracked branch and returns the remote tip's commit id.
    pub fn fetch(&self) -> Result<String> {
        run(
            self.git().args(["fetch", "origin", &self.branch]),
            "git fetch",
        )?;
        self.rev(&format!("origin/{}", self.branch))
    }

    /// Resets the checkout to a commit. The remote is the truth; any local
    /// files the reconcile pass writes are reproduced from it.
    pub fn checkout(&self, rev: &str) -> Result<()> {
        run(
            self.git().args(["reset", "--hard", rev]),
            "git reset --hard",
        )
    }

    fn rev(&self, refname: &str) -> Result<String> {
        let out = self
            .git()
            .args(["rev-parse", refname])
            .stderr(Stdio::inherit())
            .output()
            .with_context(|| format!("git rev-parse {refname}"))?;
        if !out.status.success() {
            bail!("git rev-parse {refname} exited with {}", out.status);
        }
        Ok(String::from_utf8(out.stdout)
            .context("rev-parse output")?
            .trim()
            .to_string())
    }

    fn git(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&self.dir);
        cmd
    }
}

fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}
