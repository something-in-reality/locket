//! The reconciler's data source: a local checkout of the cluster-data git
//! remote, fetched and fast-forwarded each tick. The remote is the source of
//! truth; the reconciler pulls, it never pushes. Generated files (world.json,
//! sealed blobs) are committed upstream by the operator's break-glass pass
//! before the push — the daemon builds and deploys what it pulls.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use deploy::run_visible;

/// A local checkout tracking one branch of a remote data repo.
pub struct Source {
    dir: PathBuf,
    branch: String,
}

impl Source {
    /// Ensures a checkout of `remote` at `dir` tracking `branch`: clones on
    /// first use, adopts an existing checkout otherwise.
    pub fn ensure(remote: &str, branch: &str, dir: &Path) -> Result<Self> {
        if dir.join(".git").is_dir() {
            // An adopted checkout must already track the requested remote.
            // `fetch` pulls `origin`, so a checkout left over from a different
            // `--remote` would otherwise reconcile the fleet from the wrong
            // repo with no sign anything was amiss.
            let origin = Self::capture(dir, &["remote", "get-url", "origin"])
                .context("reading the existing checkout's origin")?;
            if origin != remote {
                bail!(
                    "checkout at {} tracks `{origin}`, not `{remote}` — \
                     remove it or pass a different --work-dir",
                    dir.display()
                );
            }
        } else {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            run_visible(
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
        run_visible(
            self.git().args(["fetch", "origin", &self.branch]),
            "git fetch",
        )?;
        self.rev(&format!("origin/{}", self.branch))
    }

    /// Resets the checkout to a commit. The remote is the truth; any local
    /// files the reconcile pass writes are reproduced from it.
    pub fn checkout(&self, rev: &str) -> Result<()> {
        run_visible(
            self.git().args(["reset", "--hard", rev]),
            "git reset --hard",
        )
    }

    fn rev(&self, refname: &str) -> Result<String> {
        Self::capture(&self.dir, &["rev-parse", refname])
    }

    /// Runs a git command in `dir` and returns its trimmed stdout, bailing on
    /// a nonzero exit — for reads whose output is a value (a rev, a remote
    /// url). stderr is inherited so a failure stays visible.
    fn capture(dir: &Path, args: &[&str]) -> Result<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stderr(Stdio::inherit())
            .output()
            .with_context(|| format!("running git {}", args.join(" ")))?;
        if !out.status.success() {
            bail!("git {} exited with {}", args.join(" "), out.status);
        }
        String::from_utf8(out.stdout)
            .context("git output")
            .map(|s| s.trim().to_string())
    }

    fn git(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&self.dir);
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .expect("running git");
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn ensure_refuses_a_checkout_tracking_a_different_remote() {
        // This test drives real git; the sandboxed CI build has none on PATH,
        // so it runs only where git exists (developer machines, manual runs).
        if Command::new("git").arg("--version").output().is_err() {
            eprintln!("skipping: git is not on PATH");
            return;
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        git(dir, &["init", "-q"]);
        git(
            dir,
            &["remote", "add", "origin", "https://example.com/a.git"],
        );

        // Same remote: the existing checkout is adopted.
        assert!(Source::ensure("https://example.com/a.git", "main", dir).is_ok());

        // Different remote: refused rather than silently fetching from `a`.
        let err = Source::ensure("https://example.com/b.git", "main", dir)
            .err()
            .expect("a mismatched remote must be refused");
        assert!(err.to_string().contains("tracks"), "{err:#}");
    }
}
