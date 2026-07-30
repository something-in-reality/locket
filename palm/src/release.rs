//! `palm release` — publish `Build { revision, topology }` for remote main.
//! Topology rides the fact: the endpoints are derived from the seed here,
//! and the builder — which holds no seed — renders them into the member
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
            "remote main {} does not hold the lock its declaration authors — \
             palm apply re-authors and pushes",
            repo::short(&rev)
        )
    })?;
    if resolved.lock.log_hosts().is_empty() {
        bail!("cluster `{name}` names no log host — nothing to publish to");
    }
    let url = repo::remote_url(&root)?;
    if !same_repo(&url, &resolved.lock.repo)? {
        bail!(
            "the checkout's remote is `{url}` but the lock declares `{}` — \
             the builder fetches the declared repo, so a fact from here would \
             name a rev it cannot see; fix the declaration or the remote",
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
        // Members authenticate as themselves and the broker cannot derive
        // what they present, so the seed-holder gives each its account here
        // — before the fact that sets them converging, so a host added to
        // the declaration can read the build that names it.
        dial::provision(seed, &resolved.lock, &log).await?;
        log.publish(BUILD, &build).await.with_context(|| {
            format!(
                "build {} not published — no host converges; re-run release",
                repo::short(&rev)
            )
        })
    })?;
    println!(
        "build {} published — the cluster takes it from here",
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
