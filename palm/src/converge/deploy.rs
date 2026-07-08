//! deploy — the per-host drive: build, deliver, switch, publish. One pass,
//! no retries. stdout is the product: one line per fact, streamed as it
//! happens, never repeated.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::Seed;
use crate::converge::protocol::{self, Deploy};
use crate::converge::{activate, cache, cloud, nix, operator};
use crate::lock::manifest::HostName;
use crate::lock::resolve::{self, Resolved};
use crate::repo::remote;
use crate::seed::{identity, secret};

/// A leg of a deploy pass: a target that converges (and fails) on its own. Hosts carry
/// their roster name; the cluster-wide legs are not hosts and name themselves.
pub enum Leg {
    Host(HostName),
    Cloud,
    Publish,
    Build,
}

impl std::fmt::Display for Leg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Leg::Host(host) => host.fmt(f),
            Leg::Cloud => f.write_str("cloud"),
            Leg::Publish => f.write_str("publish"),
            Leg::Build => f.write_str("build"),
        }
    }
}

/// Fetch remote main and resolve the cluster from inside the rev — the local
/// clone contributes nothing but the pointer. A rev whose committed lock no
/// longer matches its own manifest refuses.
pub(crate) fn source(seed: &Seed, cluster: &Path) -> Result<(remote::Source, Resolved)> {
    let src = remote::fetch(cluster)?;
    let mut resolved = resolve::resolve(seed, &src.cluster)?;
    let pin = nix::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    if resolved.changed {
        bail!("pushed lock is stale — palm push re-authors it");
    }
    println!(
        "cluster `{}`: remote main {} — {} hosts",
        resolved.lock.cluster,
        remote::short(&src.rev),
        resolved.lock.hosts.len(),
    );
    Ok((src, resolved))
}

/// Drive every host toward remote main. With a builder declared, palm's part
/// is publishing the instruction and delivering what only the seed can open;
/// without one, the degenerate direct converge.
///
/// Exit contract: a nonzero exit means the deploy did not fully succeed.
/// Every failed leg — cloud converge, a host's converge, secret delivery —
/// is reported and joins the nonzero exit. Only the cache-ensure step is
/// best-effort: hosts converge while the cache catches up.
pub fn reconcile(seed: &Seed, cluster: &Path) -> Result<()> {
    let (src, resolved) = source(seed, cluster)?;
    let mut failed = Vec::new();

    // Resources converge before machines do; the rendered cloud config is a
    // materialisation of the rev, the state beside it machine-local.
    cloud::commit(seed, &resolved, &src.local)?;
    if let Err(e) = cloud::converge(&resolved, &src.local) {
        println!("cloud: failed — {e:#}");
        failed.push(Leg::Cloud);
    }

    let local = local_host(&resolved);

    if let Some(builder) = resolved.lock.builder.as_ref().map(|b| b.host.clone()) {
        // The builder cannot ride itself: palm converges it directly, every
        // other host converges through it. Secrets stay palm's alone — only
        // the seed opens them — and land before any closure activates.
        let mut built = Vec::new();
        if local.as_ref() == Some(&builder) {
            match converge(seed, &resolved, &src, builder.as_str()) {
                Ok(toplevel) => built.push((builder.clone(), toplevel)),
                Err(e) => {
                    println!("{builder}: failed — {e:#}");
                    failed.push(Leg::Host(builder.clone()));
                }
            }
        } else if let Some(host) = &local
            && let Err(e) = deliver(seed, &resolved, host.as_str())
        {
            println!("{host}: secrets not delivered — {e:#}");
            failed.push(Leg::Host(host.clone()));
        }
        ensure_cache(seed, &resolved);
        ensure_operator_standing(seed, &resolved);
        // The publish legs authenticate now that standing is in place, so their
        // failure joins the one-failure policy like every other leg instead of
        // stranding the pass.
        if let Err(e) = publish_deploys(seed, &resolved, &built, &src.rev) {
            println!("log: deploy instructions not published — {e:#}");
            failed.push(Leg::Publish);
        }
        if let Err(e) = publish_build(seed, &src, &resolved) {
            println!("log: build not published — {e:#}");
            failed.push(Leg::Build);
        }
        failed.extend(
            push_remote_secrets(seed, &resolved, local.as_ref())
                .into_iter()
                .map(Leg::Host),
        );
        return converged(&failed);
    }

    let mut built = Vec::new();
    for host in resolved.lock.hosts.keys() {
        if local.as_ref() != Some(host) {
            println!("{host}: remote — awaiting network transport");
            continue;
        }
        match converge(seed, &resolved, &src, host.as_str()) {
            Ok(toplevel) => built.push((host.clone(), toplevel)),
            Err(e) => {
                println!("{host}: failed — {e:#}");
                failed.push(Leg::Host(host.clone()));
            }
        }
    }
    ensure_cache(seed, &resolved);
    ensure_operator_standing(seed, &resolved);

    if let Err(e) = publish_deploys(seed, &resolved, &built, &src.rev) {
        println!("log: deploy instructions not published — {e:#}");
        failed.push(Leg::Publish);
    }
    failed.extend(
        push_remote_secrets(seed, &resolved, local.as_ref())
            .into_iter()
            .map(Leg::Host),
    );
    converged(&failed)
}

/// Provision the operator's read-only log reader, so a later `palm status`
/// authenticates as it off the seed. Best effort every pass, like the cache: a
/// broker not yet listening is a report, not a stop — the next ceremony
/// re-provisions.
fn ensure_operator_standing(seed: &Seed, resolved: &Resolved) {
    if resolved.lock.log.is_none() {
        return;
    }
    if let Err(e) = operator::stand(seed, &resolved.lock.cluster) {
        println!("operator: standing not renewed — {e:#}");
    }
}

/// Push resealed secrets to every remote host that exists — a host exists
/// once it has ever spoken on the status topic; a declared-but-unborn host
/// is skipped, its secrets arrive at birth. Failures join the honest exit:
/// a converged closure over stale secrets is not a finished deploy.
fn push_remote_secrets(
    seed: &Seed,
    resolved: &Resolved,
    local: Option<&HostName>,
) -> Vec<HostName> {
    let born: std::collections::BTreeSet<String> = tokio::runtime::Runtime::new()
        .ok()
        .and_then(|rt| {
            rt.block_on(async {
                let log = operator::root_log(seed, &resolved.lock.cluster)
                    .await
                    .ok()?;
                let events = log.replay(protocol::STATUS).await.ok()?;
                Some(
                    events
                        .iter()
                        .filter_map(|e| e.decode::<protocol::Status>().ok())
                        .map(|s| s.host)
                        .collect(),
                )
            })
        })
        .unwrap_or_default();

    let mut failed = Vec::new();
    for host in resolved.lock.hosts.keys() {
        if Some(host) == local || !born.contains(host.as_str()) {
            continue;
        }
        match super::deliver::push_secrets(seed, resolved, host.as_str()) {
            Ok(0) => {}
            Ok(n) => println!("{host}: secrets pushed → {n}"),
            Err(e) => {
                println!("{host}: secrets not pushed — {e:#}");
                failed.push(host.clone());
            }
        }
    }
    failed
}

/// The plane's one failure policy: per-leg isolation with an honest exit.
/// Every leg — reconcile's cloud converge, each host's converge and secret
/// delivery, build, the daemon's builder — catches its failure, reports it,
/// and continues, so one broken leg never strands the rest; the pass then
/// ends here, nonzero and naming them.
pub fn converged(failed: &[Leg]) -> Result<()> {
    if failed.is_empty() {
        return Ok(());
    }
    bail!(
        "{} leg(s) failed: {}",
        failed.len(),
        failed
            .iter()
            .map(Leg::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
}

/// Publish the one instruction a builder cluster needs: build this rev.
fn publish_build(seed: &Seed, src: &remote::Source, resolved: &Resolved) -> Result<()> {
    let build = protocol::Build {
        cluster: resolved.lock.cluster.clone(),
        url: src.url.clone(),
        rev: src.rev.clone(),
    };
    // Losing the build request leaves the whole cluster unconverged — the
    // builder never gets the rev to build from.
    let rev = remote::short(&src.rev);
    let hosts = resolved
        .lock
        .hosts
        .keys()
        .map(|h| h.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let unconverged = || {
        format!(
            "log unreachable — build {rev} not published, no host converges: \
             {hosts} (the builder deploys through the log)"
        )
    };
    tokio::runtime::Runtime::new()?.block_on(async {
        let log = operator::root_log(seed, &resolved.lock.cluster)
            .await
            .with_context(unconverged)?;
        log.publish(protocol::BUILD, &build)
            .await
            .with_context(unconverged)?;
        println!(
            "build {} published — the builder takes it from here",
            remote::short(&src.rev)
        );
        Ok(())
    })
}

/// Author the cluster from the local tree: resolve, pin, write the lock and
/// the cloud config. The one verb that writes the repo — everything else
/// reads remote main.
pub fn lock(seed: &Seed, cluster: &Path) -> Result<Vec<PathBuf>> {
    let mut resolved = resolve::resolve(seed, cluster)?;
    let pin = nix::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    resolved.commit()?;
    // The paths this re-author owns: the lock and the rendered cloud config.
    // push commits exactly these and refuses anything else that appeared.
    let mut authored = vec![resolved.path.clone()];
    authored.extend(cloud::commit(seed, &resolved, &resolved.root)?);
    resolved.report();
    Ok(authored)
}

/// Build host closures from remote main; no machine is touched. `host`
/// scopes to one — cross-system hosts fail to build locally until remote
/// builders exist.
pub fn build(seed: &Seed, cluster: &Path, host: Option<&str>) -> Result<()> {
    let (src, resolved) = source(seed, cluster)?;
    let mut failed = Vec::new();
    for name in resolved.lock.hosts.keys() {
        if host.is_some_and(|h| h != name.as_str()) {
            continue;
        }
        match nix::build(
            &src.root,
            &resolved.path,
            name.as_str(),
            "toplevel",
            resolved.lock.jobs(),
            resolved.lock.cores(),
        ) {
            Ok(toplevel) => println!("{name}: {}", toplevel.display()),
            Err(e) => {
                println!("{name}: failed — {e:#}");
                failed.push(Leg::Host(name.clone()));
            }
        }
    }
    converged(&failed)
}

/// Publish each built closure as a deploy instruction — the record palm-daemon
/// acts on. A converged host is already switched, so a lost instruction is
/// otherwise silent: any failure names the built-but-unpublished hosts and
/// keeps the nonzero exit.
fn publish_deploys(
    seed: &Seed,
    resolved: &Resolved,
    built: &[(HostName, PathBuf)],
    rev: &str,
) -> Result<()> {
    if built.is_empty() {
        return Ok(());
    }
    // The built hosts from `at` onward whose instruction never landed.
    let undelivered = |at: usize| {
        format!(
            "log unreachable — no instructions delivered: {} \
             (converged hosts are already switched)",
            built[at..]
                .iter()
                .map(|(h, _)| h.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    tokio::runtime::Runtime::new()?.block_on(async {
        let log = operator::root_log(seed, &resolved.lock.cluster)
            .await
            .with_context(|| undelivered(0))?;
        for (i, (host, toplevel)) in built.iter().enumerate() {
            let deploy = Deploy {
                host: host.as_str().to_string(),
                closure: toplevel.display().to_string(),
                rev: rev.to_string(),
            };
            log.publish(protocol::DEPLOY, &deploy)
                .await
                .with_context(|| undelivered(i))?;
            println!("{host}: deploy published");
        }
        Ok(())
    })
}

fn local_host(resolved: &Resolved) -> Option<HostName> {
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    let name = hostname.trim();
    resolved
        .lock
        .hosts
        .keys()
        .find(|h| h.as_str() == name)
        .cloned()
}

fn converge(seed: &Seed, resolved: &Resolved, src: &remote::Source, host: &str) -> Result<PathBuf> {
    let toplevel = nix::build(
        &src.root,
        &resolved.path,
        host,
        "toplevel",
        resolved.lock.jobs(),
        resolved.lock.cores(),
    )?;
    let switched = activate::current_generation().as_deref() != Some(&toplevel);
    // Content before the switch: a unit the new closure starts may read a
    // delivered secret in its first breath.
    deliver(seed, resolved, host)?;
    if switched {
        activate::deliver_key(seed, &resolved.lock.cluster, host)?;
        activate::activate(&toplevel)?;
        println!("{host}: switched → {}", short(&toplevel));
    } else {
        println!("{host}: converged — unchanged ({})", short(&toplevel));
    }
    Ok(toplevel)
}

/// Everything only the seed can produce, delivered every pass: sealed
/// `.secret` plaintexts and the derived credentials the host's cluster
/// services read. A `.secret` can change without the closure changing.
fn deliver(seed: &Seed, resolved: &Resolved, host: &str) -> Result<()> {
    let entry = &resolved.lock.hosts[host];
    let humans: Vec<String> = entry
        .users
        .iter()
        .map(|a| a.name.clone())
        .filter(|n| n != "root")
        .collect();
    let mut delivered = secret::deliver(seed, &resolved.root, &entry.features, &humans)?;
    for (dst, content) in derived(seed, resolved, host)? {
        activate::install(&dst, content.as_bytes())?;
        delivered.push(dst);
    }
    if !delivered.is_empty() {
        println!("{host}: secrets → {}", delivered.join(", "));
    }
    Ok(())
}

/// The derived credentials `host`'s roles read, as `(destination, content)`.
pub(crate) fn derived(
    seed: &Seed,
    resolved: &Resolved,
    host: &str,
) -> Result<Vec<(String, zeroize::Zeroizing<String>)>> {
    let cluster = &resolved.lock.cluster;
    let mut out = Vec::new();
    // Every host holds its own opener: pushed secret bundles are resealed to
    // it, and only it, before they travel.
    out.push((
        "/var/lib/secrets/identity.age".to_string(),
        identity::host_secret_identity(seed, cluster, host)?,
    ));
    if resolved.lock.log.is_some() {
        // Every member consumes the log; the broker's host reads the server
        // half of the same leaf.
        out.push((
            "/var/lib/secrets/log.token".to_string(),
            identity::log_token(seed, cluster)?,
        ));
        if resolved.lock.log.as_ref().map(HostName::as_str) == Some(host) {
            out.push((
                "/var/lib/secrets/log-env".to_string(),
                zeroize::Zeroizing::new(format!(
                    "IGGY_ROOT_PASSWORD={}\n",
                    identity::log_token(seed, cluster)?.trim()
                )),
            ));
        }
    }
    if resolved.lock.cache.as_ref().map(|c| c.host.as_str()) == Some(host) {
        out.push((
            "/var/lib/secrets/attic-env".to_string(),
            cache::env_file(seed, cluster)?,
        ));
    }
    if resolved.lock.builder.as_ref().map(|b| b.host.as_str()) == Some(host) {
        out.push((
            "/var/lib/secrets/attic-push.token".to_string(),
            cache::push_token(seed, cluster)?,
        ));
    }
    Ok(out)
}

/// Best-effort every pass: the cache converges to the derived facts once its
/// host listens. Failure is a report, not a stop — hosts converge fine while
/// the cache catches up.
fn ensure_cache(seed: &Seed, resolved: &Resolved) {
    if resolved.lock.cache.is_none() {
        return;
    }
    if let Err(e) = cache::ensure(seed, &resolved.lock.cluster) {
        println!("cache: not ensured — {e:#}");
    }
}

fn short(store_path: &Path) -> String {
    store_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| store_path.display().to_string())
}
