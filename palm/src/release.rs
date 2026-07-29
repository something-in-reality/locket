//! `palm release` — publish `Build { revision, topology }` for remote main.
//! Topology rides the fact: the endpoints are derived from the seed here,
//! and the builder — which holds no seed — renders them into the member
//! configs it builds. From the fact on, the cluster builds and deploys
//! itself; palm dials nothing but the log.

use std::path::Path;

use anyhow::{Context, Result, bail};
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
    if url != resolved.lock.repo {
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
