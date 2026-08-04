//! `palm release` — publish `Build { revision, topology }` for remote main.
//! Topology is carried in the fact: the endpoints are derived from the seed here,
//! and the builder — which holds no seed — renders them into the host
//! configs it builds. From the fact on, the cluster builds and deploys
//! itself; palm dials nothing but the log.

use std::path::Path;

use anyhow::{Context, Result, bail};
use builder::repo::github_slug;
use protocol::BUILD;

use crate::seed::{Seed, topology};
use crate::{check, dial, repo, resolve};

pub fn run(seed: &Seed, cluster: &Path) -> Result<()> {
    let (root, name) = resolve::locate(cluster)?;

    // The pushed rev is what the builder will fetch; resolve from inside it,
    // so the working tree is never a source and a stale lock refuses.
    let rev = repo::remote_main_rev(&root)?;
    let fetched = repo::fetch_rev(&root, &rev)?;
    let resolved = check::verify(&fetched.join("clusters").join(&name)).with_context(|| {
        format!(
            "remote main {} carries a lock its declaration does not re-author; release \
             publishes only a rev whose lock is current — run palm apply to re-author \
             and push it",
            repo::short(&rev)
        )
    })?;
    if resolved.lock.log_hosts().is_empty() {
        bail!(
            "cluster `{name}` declares no log host and release publishes to the log — \
             declare one in cluster.toml, then run palm apply"
        );
    }
    let url = repo::remote_url(&root)?;
    if !same_repo(&url, &resolved.lock.repo)? {
        bail!(
            "this checkout's remote is `{url}` and the lock declares `{}`; the builder fetches \
             the declared repo, so a fact published here would name a rev it cannot see — \
             point the remote at the declared repo, or declare this one and run palm apply",
            resolved.lock.repo
        );
    }

    let build = protocol::Build {
        revision: rev.clone(),
        topology: Some(topology(seed, &resolved.lock)),
    };
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let log = dial::log(seed, &resolved.lock).await?;
        // Hosts authenticate as themselves and the broker cannot derive what
        // they present, so the seed owner gives each its account here —
        // before the fact that sets them converging, so a host added to the
        // declaration can read the build that names it.
        dial::provision(seed, &resolved.lock, &log).await?;
        log.publish(BUILD, &build).await.with_context(|| {
            format!(
                "publishing build {} to the log; until it lands no host converges — \
                 run palm release again",
                repo::short(&rev)
            )
        })
    })?;
    println!(
        "build {} published — hosts converge from the log",
        repo::short(&rev)
    );
    Ok(())
}

/// Whether the checkout's remote and the lock's declared repo are one repo.
/// Both sides go through the slug palm's push and the builder's fetch
/// normalise to, so the transport and a trailing `.git` decide nothing and a
/// genuinely different repo is still refused.
fn same_repo(remote: &str, declared: &str) -> Result<bool> {
    let remote =
        github_slug(remote).with_context(|| format!("the checkout's remote is `{remote}`"))?;
    let declared =
        github_slug(declared).with_context(|| format!("the lock declares `{declared}`"))?;
    Ok(remote == declared)
}

#[cfg(test)]
mod tests {
    use super::same_repo;

    const DECLARED: &str = "https://github.com/012-dev/infra.git";

    /// The builder fetches through the slug and the push writes through it, so
    /// an ssh remote for the declared repo is the declared repo — and another
    /// repo is still another repo.
    #[test]
    fn any_transport_for_the_declared_repo_is_the_declared_repo() {
        for remote in [
            "git@github.com:012-dev/infra.git",
            "git@github.com:012-dev/infra",
            "https://github.com/012-dev/infra",
            DECLARED,
        ] {
            assert!(same_repo(remote, DECLARED).unwrap(), "{remote}");
        }
        assert!(!same_repo("git@github.com:012-dev/other.git", DECLARED).unwrap());
        assert!(same_repo("/srv/git/infra.git", DECLARED).is_err());
    }
}
