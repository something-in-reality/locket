//! [`observe`]: what a run reads of the world before it plans, [`Observed`]: the log's folds, the
//! configuration of each system the log's newest `Declaration` names, and each host's machine.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use control::{Declaration, Folds};
use futures_util::future::join_all;
use identity::Name;
use log::{Record, Undecoded};
use nix::Daemon;
use provider::Driver;
use tracing::debug;

use crate::evaluate::Declared;
use crate::reach::Reach;
use crate::render;

/// What a run read of the world.
#[derive(Debug)]
pub struct Observed {
    /// The log's folds, or `None` when no store host answered within [`log::ANSWER`].
    pub log: Option<Folds>,
    /// The configuration of each system the newest `Declaration` names, by host, where nix's
    /// store holds its derivation.
    pub held: BTreeMap<Name, build::System>,
    /// Each host's machine, by name.
    pub machines: BTreeMap<Name, Result<Machine>>,
}

/// A host's machine, as its driver observed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Machine {
    /// It exists, as its driver read it.
    Made(provider::Machine),
    /// It exists where this machine does not reach it: a machine of another computer, reached on
    /// the locket's network ([`provider::Error::Unreachable`]).
    Elsewhere,
    /// It does not exist.
    Absent,
}

/// Observes the world for `declared`: folds the log `reach` reaches, the configurations of the
/// systems its newest `Declaration` names from nix's store at `nix`, and each host's machine
/// through its driver of `drivers`.
///
/// A log that does not answer is observed as `None`, and a `Declaration` this build cannot read
/// is warned of.
///
/// # Errors
///
/// The log refusing the operator.
pub async fn observe(
    reach: &Reach,
    declared: &Declared,
    drivers: &BTreeMap<Name, &dyn Driver>,
    nix: &Path,
) -> Result<Observed> {
    let (log, machines) = tokio::join!(fold(reach), machines(declared, drivers));
    let log = log?;
    let newest = log.as_ref().and_then(|folds| {
        let borrowed = folds.borrow();
        borrowed.declaration().map(|newest| newest.payload.clone())
    });
    let held = match newest {
        Some(newest) => held(&newest, nix).await,
        None => BTreeMap::new(),
    };
    Ok(Observed {
        log,
        held,
        machines,
    })
}

/// Folds the log, or returns `None` when it does not answer; warns of a newest `Declaration`
/// this build cannot read.
async fn fold(reach: &Reach) -> Result<Option<Folds>> {
    let log = reach.log();
    let undecoded = log.fold(
        |newest: &mut Option<Record<Undecoded<Declaration>>>, record| {
            *newest = Some(record);
        },
    );
    let folded = tokio::try_join!(Folds::fold(log), undecoded);
    let (folds, undecoded) = match folded {
        Ok(folded) => folded,
        Err(error) if error.is_transient() => {
            debug!(error = %identity::Report::new(&error), "log did not answer");
            return Ok(None);
        }
        Err(error) => return Err(anyhow::Error::from(error).context("failed to fold the log")),
    };
    if let Some(newest) = undecoded.borrow().as_ref()
        && let Err(error) = newest.payload.decoded()
    {
        let error = identity::Report::new(&error);
        anstream::eprintln!("warning: declaration {} unreadable: {error}", newest.offset);
        render::advise("update locket");
    }
    Ok(Some(folds))
}

/// Returns the configuration of each system `newest` names, by host, read from nix's store at
/// `nix` where it holds the system's derivation.
async fn held(newest: &Declaration, nix: &Path) -> BTreeMap<Name, build::System> {
    let Ok(mut daemon) = Daemon::connect(nix).await else {
        return BTreeMap::new();
    };
    let mut held = BTreeMap::new();
    for (name, host) in newest.topology().hosts() {
        let Some(build) = newest.build(*host) else {
            continue;
        };
        // A configuration this store does not hold, or fails to read, leaves the plan's line
        // without the changes it would name.
        if let Ok(Some(system)) = build::System::of_derivation(build.drv_path(), &mut daemon).await
        {
            held.insert(name.clone(), system);
        }
    }
    held
}

/// Observes each host's machine of `declared` through its driver of `drivers`.
pub async fn machines(
    declared: &Declared,
    drivers: &BTreeMap<Name, &dyn Driver>,
) -> BTreeMap<Name, Result<Machine>> {
    let observed = declared
        .required
        .hosts
        .iter()
        .map(|(name, host)| async move {
            let driver = drivers[name];
            let machine = match driver.observe(host).await {
                Ok(Some(machine)) => Ok(Machine::Made(machine)),
                Ok(None) => Ok(Machine::Absent),
                Err(provider::Error::Unreachable { .. }) => Ok(Machine::Elsewhere),
                Err(error) => Err(anyhow::Error::from(error)
                    .context(format!("failed to observe the machine of host `{name}`"))),
            };
            (name.clone(), machine)
        });
    join_all(observed).await.into_iter().collect()
}
