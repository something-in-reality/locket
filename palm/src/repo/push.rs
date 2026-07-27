//! `palm push`: the release ceremony, the plane's one trigger. Refuse a dirty
//! tree, re-author every cluster, commit what changed, push — then the log
//! legs: publish the Build fact the builder consumes, provision the operator,
//! push secrets to every enrolled host, converge cloud resources. Members
//! converge themselves from the Deploy facts the builder publishes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use event_log::Log;
use zeroize::Zeroizing;

use crate::Seed;
use crate::converge::{build, cloud, converged, deliver, leg, nix, operator, protocol};
use crate::lock::resolve::{self, Resolved};
use crate::repo::remote;
use crate::seed::{identity, secret};

/// The sealed push credential at the repo root: one token, explicit, opened
/// only for the moment of the push. Each request carries exactly one
/// credential — a second token is a second remote, not a second header.
const REMOTE_SECRET: &str = "remote.secret";

/// Exit contract: a nonzero exit means the release did not fully land.
/// Everything up to the git push is fail-fast — nothing shipped, re-run.
/// Past it the rev is truth and each remaining leg fails on its own,
/// reported by name (`converged`); the ceremony is idempotent, re-run it.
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
            authored.extend(author(seed, &dir)?);
        }
    }
    commit_authored(&root, &authored)?;
    push(seed, &root)?;

    // The pushed rev is truth; the rest of the ceremony acts on it. `source`
    // re-reads remote main, so the legs publish exactly what shipped.
    let (src, resolved) = build::source(seed, cluster)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let mut failed = Vec::new();
    if resolved.lock.log.is_some() {
        // One log session serves every log leg, opened as the broker root;
        // each leg that needs it fails on its own if the open failed.
        let log = runtime.block_on(operator::root_log(seed, &resolved.lock.cluster));
        leg(&mut failed, "build", || {
            publish_build(&runtime, &log, &src, &resolved)
        });
        ensure_operator_reader(seed, &resolved, &runtime, &log);
        push_secrets(&mut failed, seed, &resolved, &runtime, &log);
    }
    // Resources are declarations of the same rev; a member droplet the render
    // adds exists before that host enrols.
    leg(&mut failed, "cloud", || {
        cloud::converge(&resolved, &src.local)
    });
    converged(&failed)
}

/// Author the cluster from the local tree: resolve, pin, write the lock and
/// the rendered cloud config. The one verb that writes the repo — everything
/// else reads remote main.
pub fn author(seed: &Seed, cluster: &Path) -> Result<Vec<PathBuf>> {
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

/// Push HEAD to remote main with the repo's sealed credential.
fn push(seed: &Seed, root: &Path) -> Result<()> {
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

    let url = remote::push_url(root)?;

    // Exactly one credential, by construction: the empty helper clears the
    // ambient list (system/global helpers would otherwise answer first), the
    // url is https so no ssh agent is consulted, and the token reaches git
    // through the environment, never argv or disk.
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

/// The ceremony's one log session, demanded by a leg: a session that failed
/// to open fails the leg with the open error.
fn live(log: &Result<Log>) -> Result<&Log> {
    log.as_ref().map_err(|e| anyhow!("{e:#}"))
}

/// Publish the one instruction the cluster follows: build this rev. The
/// builder builds every host — its own included — and publishes a Deploy per
/// host; each member converges itself.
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
    // A push whose fact never published is a ceremony incomplete — the
    // builder never gets the rev, no host converges.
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
             {hosts} (re-run the push)"
        )
    };
    let log = live(log).with_context(unconverged)?;
    runtime
        .block_on(log.publish(protocol::BUILD, &build))
        .with_context(unconverged)?;
    println!("build {rev} published — the builder takes it from here");
    Ok(())
}

/// Provision the operator's read-only log reader, so a later `palm status`
/// authenticates as it off the seed. Best effort every ceremony: a broker not
/// yet listening is a report, not a stop — the next ceremony re-provisions.
fn ensure_operator_reader(
    seed: &Seed,
    resolved: &Resolved,
    runtime: &tokio::runtime::Runtime,
    log: &Result<Log>,
) {
    let provisioned = live(log).and_then(|log| {
        let token = identity::operator_log_token(seed, &resolved.lock.cluster)?;
        runtime.block_on(log.ensure_reader(identity::OPERATOR_LOG_USER, token.trim()))
    });
    if let Err(e) = provisioned {
        println!("operator: log reader not provisioned — {e:#}");
    }
}

/// Push resealed secrets to every enrolled host — a host is enrolled once it
/// has ever spoken on the status topic; one that never has is skipped, and its
/// secrets arrive on the first push after it speaks. The host palm stands on is
/// enrolled like any other: its member's deliver handler answers on the mesh.
/// Failures join the honest exit — a converged closure over stale secrets is
/// not a finished release, and an unreadable set fails as its own `secrets` leg.
fn push_secrets(
    failed: &mut Vec<String>,
    seed: &Seed,
    resolved: &Resolved,
    runtime: &tokio::runtime::Runtime,
    log: &Result<Log>,
) {
    let born = live(log).and_then(|log| {
        runtime.block_on(async {
            let events = log.replay(protocol::STATUS).await?;
            Ok(events
                .iter()
                .filter_map(|e| e.decode::<protocol::Status>().ok())
                .map(|s| s.host)
                .collect::<BTreeSet<String>>())
        })
    });
    let born = match born {
        Ok(born) => born,
        Err(e) => {
            println!("secrets: enrolled hosts unknown — {e:#}");
            failed.push("secrets".to_string());
            return;
        }
    };
    for host in resolved.lock.hosts.keys() {
        if !born.contains(host.as_str()) {
            continue;
        }
        leg(failed, host.as_str(), || {
            match deliver::push_secrets(seed, resolved, host.as_str(), runtime)
                .context("secrets not pushed")?
            {
                0 => {}
                n => println!("{host}: secrets pushed → {n}"),
            }
            Ok(())
        });
    }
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
/// wrote — the paths `author` returned. Any other path in the porcelain
/// appeared from outside this push (an editor autosave, a concurrent agent)
/// and is refused by name, never committed under the machine's credential.
/// The guarantee is constructive: push commits only what it wrote.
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
