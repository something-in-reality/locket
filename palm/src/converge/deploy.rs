//! deploy — the per-host drive: build, deliver, switch, publish. One pass,
//! no retries. stdout is the product: one line per fact, streamed as it
//! happens, never repeated.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use event_log::Log;

use crate::Seed;
use crate::converge::protocol::{self, Deploy};
use crate::converge::{activate, cache, cloud, nix, operator, roles};
use crate::lock::manifest::HostName;
use crate::lock::resolve::{self, Resolved};
use crate::repo::remote;
use crate::seed::{identity, secret};

/// Run one leg of a pass — a target that converges (and fails) on its own.
/// A failure is printed and joins `failed` by name, never propagated: per-leg
/// isolation, honest exit (`converged`).
fn leg(failed: &mut Vec<String>, name: &str, run: impl FnOnce() -> Result<()>) {
    if let Err(e) = run() {
        println!("{name}: failed — {e:#}");
        failed.push(name.to_string());
    }
}

/// The ceremony's one log session, demanded by a leg: a session that failed
/// to open fails the leg with the open error.
fn live(log: &Result<Log>) -> Result<&Log> {
    log.as_ref().map_err(|e| anyhow!("{e:#}"))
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
    let runtime = tokio::runtime::Runtime::new()?;
    let mut failed = Vec::new();

    // Resources converge before machines do; the rendered cloud config is a
    // materialisation of the rev, the state beside it machine-local.
    cloud::commit(seed, &resolved, &src.local)?;
    leg(&mut failed, "cloud", || {
        cloud::converge(&resolved, &src.local)
    });

    let local = local_host(&resolved);
    let builder = resolved.lock.builder.as_ref().map(|b| b.host.clone());

    // The whole builder/degenerate difference: which hosts this pass
    // converges directly. The builder cannot ride itself — palm converges it,
    // every other host converges through the log; without a builder, palm
    // converges whatever host it stands on. Secrets stay palm's alone — only
    // the seed opens them — and land before any closure activates.
    let mut built = Vec::new();
    for host in resolved.lock.hosts.keys() {
        let direct = builder.as_ref().is_none_or(|b| b == host);
        if local.as_ref() == Some(host) {
            if direct {
                leg(&mut failed, host.as_str(), || {
                    let toplevel = converge(seed, &resolved, &src, host.as_str())?;
                    built.push((host.clone(), toplevel));
                    Ok(())
                });
            } else {
                leg(&mut failed, host.as_str(), || {
                    deliver(seed, &resolved, host.as_str()).context("secrets not delivered")
                });
            }
        } else if builder.is_none() {
            println!("{host}: remote — awaiting network transport");
        }
    }

    ensure_cache(seed, &resolved);

    // One log session serves every log-facing leg, opened once the converges
    // may have stood the broker up; each leg that needs it fails on its own
    // if the open failed.
    let log = runtime.block_on(operator::root_log(seed, &resolved.lock.cluster));
    ensure_operator_standing(seed, &resolved, &runtime, &log);
    leg(&mut failed, "publish", || {
        publish_deploys(&runtime, &log, &built, &src.rev)
    });
    if builder.is_some() {
        leg(&mut failed, "build", || {
            publish_build(&runtime, &log, &src, &resolved)
        });
    }
    push_remote_secrets(&mut failed, seed, &resolved, local.as_ref(), &runtime, &log);
    converged(&failed)
}

/// Provision the operator's read-only log reader, so a later `palm status`
/// authenticates as it off the seed. Best effort every pass, like the cache: a
/// broker not yet listening is a report, not a stop — the next ceremony
/// re-provisions.
fn ensure_operator_standing(
    seed: &Seed,
    resolved: &Resolved,
    runtime: &tokio::runtime::Runtime,
    log: &Result<Log>,
) {
    if resolved.lock.log.is_none() {
        return;
    }
    let stood = live(log)
        .and_then(|log| runtime.block_on(operator::stand(seed, &resolved.lock.cluster, log)));
    if let Err(e) = stood {
        println!("operator: standing not renewed — {e:#}");
    }
}

/// Push resealed secrets to every remote host that exists — a host exists
/// once it has ever spoken on the status topic; a declared-but-unborn host
/// is skipped, its secrets arrive at birth. Failures join the honest exit:
/// a converged closure over stale secrets is not a finished deploy, and an
/// unreadable born set fails the pass as its own `secrets` leg.
fn push_remote_secrets(
    failed: &mut Vec<String>,
    seed: &Seed,
    resolved: &Resolved,
    local: Option<&HostName>,
    runtime: &tokio::runtime::Runtime,
    log: &Result<Log>,
) {
    if resolved.lock.log.is_none() {
        // No log, no status topic: no host was ever born, nothing to push.
        return;
    }
    let born = live(log).and_then(|log| {
        runtime.block_on(async {
            let events = log.replay(protocol::STATUS).await?;
            Ok(events
                .iter()
                .filter_map(|e| e.decode::<protocol::Status>().ok())
                .map(|s| s.host)
                .collect::<std::collections::BTreeSet<String>>())
        })
    });
    let born = match born {
        Ok(born) => born,
        Err(e) => {
            println!("secrets: born hosts unknown — {e:#}");
            failed.push("secrets".to_string());
            return;
        }
    };
    for host in resolved.lock.hosts.keys() {
        if Some(host) == local || !born.contains(host.as_str()) {
            continue;
        }
        leg(failed, host.as_str(), || {
            match super::deliver::push_secrets(seed, resolved, host.as_str(), runtime)
                .context("secrets not pushed")?
            {
                0 => {}
                n => println!("{host}: secrets pushed → {n}"),
            }
            Ok(())
        });
    }
}

/// The plane's one failure policy: per-leg isolation with an honest exit.
/// Every leg — reconcile's cloud converge, each host's converge and secret
/// delivery, the publish legs, the daemon's builder — is caught and reported
/// by name (`leg`), so one broken leg never strands the rest; the pass then
/// ends here, nonzero and naming them.
pub fn converged(failed: &[String]) -> Result<()> {
    if failed.is_empty() {
        return Ok(());
    }
    bail!("{} leg(s) failed: {}", failed.len(), failed.join(", "));
}

/// Publish the one instruction a builder cluster needs: build this rev.
fn publish_build(
    runtime: &tokio::runtime::Runtime,
    log: &Result<Log>,
    src: &remote::Source,
    resolved: &Resolved,
) -> Result<()> {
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
    let log = live(log).with_context(unconverged)?;
    runtime
        .block_on(log.publish(protocol::BUILD, &build))
        .with_context(unconverged)?;
    println!("build {rev} published — the builder takes it from here");
    Ok(())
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
        leg(&mut failed, name.as_str(), || {
            let toplevel = nix::build(
                &src.root,
                &resolved.path,
                name.as_str(),
                "toplevel",
                resolved.lock.jobs(),
                resolved.lock.cores(),
            )?;
            println!("{name}: {}", toplevel.display());
            Ok(())
        });
    }
    converged(&failed)
}

/// Publish each built closure as a deploy instruction — the record palm-daemon
/// acts on. A converged host is already switched, so a lost instruction is
/// otherwise silent: any failure names the built-but-unpublished hosts and
/// keeps the nonzero exit.
fn publish_deploys(
    runtime: &tokio::runtime::Runtime,
    log: &Result<Log>,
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
    let log = live(log).with_context(|| undelivered(0))?;
    runtime.block_on(async {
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
    // Every host holds its own opener: pushed secret bundles are resealed to
    // it, and only it, before they travel.
    let mut out = vec![(
        "/var/lib/secrets/identity.age".to_string(),
        identity::host_secret_identity(seed, cluster, host)?,
    )];
    // Every member consumes the log.
    if resolved.lock.log.is_some() {
        out.push((
            "/var/lib/secrets/log.token".to_string(),
            identity::log_token(seed, cluster)?,
        ));
    }
    for role in roles::of_lock(&resolved.lock) {
        if role.holds(host)
            && let Some(credential) = role.credential
        {
            out.push((
                credential.dst.to_string(),
                (credential.derive)(seed, cluster)?,
            ));
        }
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
