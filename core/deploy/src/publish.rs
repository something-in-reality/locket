//! [`publish`]: each host's system made known to the locket. Its closure is added to the
//! operator's blob store, the `Declaration` is appended conditional on the newest the plan read,
//! in one batch with a job of each platform building the systems no run has built
//! ([`control::fold::Ref::unbuilt`]), and the closures are served until a store host holds them.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use control::{Build, Declaration, Folds};
use futures_util::future::{select_ok, try_join_all};
use identity::{EndpointId, Host, Id, Name};
use log::{Batch, Offset};
use nix::Daemon;
use tokio::time::Instant;

use crate::evaluate::Declared;
use crate::machines::Changed;
use crate::plan::{Against, Plan};
use crate::reach::Reach;
use crate::{HOLD, QUIET, Refusal, render};

/// How often a store host that does not answer is asked again, when the run changed its machine.
const RESTARTING: Duration = Duration::from_secs(2);

/// A `Declaration` appended: its offset, the hosts `deploy` waits for, and the log's folds.
#[derive(Debug)]
pub struct Published {
    /// The offset of the `Declaration`.
    pub offset: Offset,
    /// The `Declaration`.
    pub declaration: Declaration,
    /// Each host `deploy` waits for, by name ([`control::fold::Ref::awaits`]).
    pub awaited: BTreeMap<Name, Id<Host>>,
    /// The log's folds.
    pub folds: Folds,
}

/// Publishes `declared` as `plan` planned it: adds each system's closure from nix's `daemon` to
/// the blob store `reach` serves, appends the `Declaration` and the jobs that build its systems,
/// and serves the closures until a store host holds them, for at most [`HOLD`]. When the run
/// `changed` a store host's machine, a log that does not answer is asked again every two seconds
/// for up to [`QUIET`], and then the tail of each such host's console is printed; otherwise it
/// fails at once.
///
/// A store host that does not hold the closures in time is reported, and the hosts' records
/// decide what follows.
///
/// # Errors
///
/// - [`Refusal::Declaration`] if the `Declaration` refuses a build.
/// - [`Refusal::Unread`] if the plan read no log and the log now holds a `Declaration`.
/// - [`Refusal::Superseded`] if another `Declaration` was appended after the one the plan read.
/// - The closures failing to add, and the log refusing the append or not answering.
pub async fn publish(
    reach: &Reach,
    declared: &Declared,
    plan: &Plan,
    daemon: &mut Daemon,
    changed: &Changed<'_>,
) -> Result<Published> {
    let mut builds = BTreeMap::new();
    let mut held = Vec::new();
    for (name, host) in &declared.hosts {
        let added = closure::add(reach.blobs(), host.derivation.drv_path(), daemon).await;
        let (closure, tag) =
            added.with_context(|| format!("failed to add the closure of host `{name}`"))?;
        held.push(tag);
        let build = Build {
            derivation: host.derivation.clone(),
            closure,
            platform: host.platform,
        };
        builds.insert(host.id, build);
    }
    let declaration = Declaration::new(declared.topology.clone(), builds)
        .map_err(Refusal::from)?
        .with_relay(declared.relay.clone());
    reach.declare(&declaration);
    let stores = declared.topology.roles().store();
    let restarted: Vec<&Name> = stores
        .iter()
        .filter(|host| changed.contains(host))
        .collect();
    let folds = match fold(reach, !restarted.is_empty()).await {
        Ok(folds) => folds,
        Err(error) => {
            changed.print_consoles(restarted).await;
            return Err(error);
        }
    };
    let (newest, jobs, awaited) = {
        let borrowed = folds.borrow();
        let newest = borrowed.declaration().map(|newest| newest.offset);
        let read = plan.against.newest().map(|newest| newest.offset);
        match (&plan.against, newest) {
            (Against::Nothing, Some(_)) => return Err(Refusal::Unread.into()),
            (_, newest) if newest != read => return Err(Refusal::Superseded.into()),
            _ => {}
        }
        let awaited = (plan.hosts.iter())
            .filter(|planned| planned.skipped.is_none())
            .filter(|planned| borrowed.awaits(planned.id, planned.change, &planned.system))
            .map(|planned| (planned.host.clone(), planned.id))
            .collect();
        (newest, borrowed.unbuilt(&declaration), awaited)
    };
    let mut batch = Batch::new();
    batch.put_after(&declaration, newest);
    for job in &jobs {
        batch.put(job);
    }
    let committed = reach.log().writer().commit(&batch).await;
    let offset = match committed {
        Ok(offsets) => offsets.start,
        Err(log::Error::Conflict { .. }) => return Err(Refusal::Superseded.into()),
        Err(error) => {
            return Err(anyhow::Error::from(error).context("failed to append the declaration"));
        }
    };
    let stores = declared.topology.roles().store().iter();
    let stores: Vec<(Name, EndpointId)> = stores
        .map(|name| (name.clone(), declared.topology.hosts()[name].into()))
        .collect();
    let closures: Vec<_> = declaration
        .builds()
        .values()
        .map(|build| build.closure)
        .collect();
    if let Err(error) = hold(reach.blobs(), &stores, &closures).await {
        render::failed("", &error);
    }
    for tag in held {
        reach.blobs().keep_unnamed(tag);
    }
    Ok(Published {
        offset,
        declaration,
        awaited,
        folds,
    })
}

/// Folds the log; when `restarted`, a log that does not answer is asked again every
/// [`RESTARTING`] for up to [`QUIET`], said once on standard error.
async fn fold(reach: &Reach, restarted: bool) -> Result<Folds> {
    let deadline = Instant::now() + QUIET;
    let mut said = false;
    loop {
        match Folds::fold(reach.log()).await {
            Ok(folds) => return Ok(folds),
            Err(error) if restarted && error.is_transient() && Instant::now() < deadline => {
                if !said {
                    eprintln!(
                        "waiting for a store host to answer: this deploy changed its machine"
                    );
                    said = true;
                }
                tokio::time::sleep(RESTARTING).await;
            }
            Err(error) => {
                return Err(anyhow::Error::from(error).context("no store host reachable"));
            }
        }
    }
}

/// Returns once a store host of `stores` holds every closure of `closures`, naming it.
///
/// # Errors
///
/// No store host holding them within [`HOLD`], or each failing.
async fn hold(
    blobs: &blob::Store,
    stores: &[(Name, EndpointId)],
    closures: &[control::Closure],
) -> Result<Name> {
    if stores.is_empty() {
        return Err(anyhow!("missing host of role `store`"));
    }
    let observed = stores.iter().map(|(name, id)| {
        Box::pin(async move {
            let held =
                (closures.iter()).map(|closure| blobs.await_completion(closure.content(), *id));
            try_join_all(held)
                .await
                .with_context(|| format!("failed to send systems to store host `{name}`"))?;
            Ok::<_, anyhow::Error>(name.clone())
        })
    });
    let held = tokio::time::timeout(HOLD, select_ok(observed)).await;
    let held = held.map_err(|_| {
        anyhow!(
            "timed out sending systems to a store host after {}",
            render::duration(HOLD)
        )
    })?;
    held.map(|(name, _)| name)
}
