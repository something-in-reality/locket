//! [`observe`]: what a run reads of the locket before it plans, [`Observed`]: the log's folds, and
//! the configuration of each system the log's newest `Declaration` names.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use control::{Declaration, Folds};
use identity::Name;
use log::{Record, Undecoded};
use nix::Daemon;
use tracing::debug;

use crate::reach::Reach;
use crate::render;

/// What a run read of the locket.
#[derive(Debug)]
pub struct Observed {
    /// The log's folds, or `None` when no store host answered within [`log::ANSWER`].
    pub log: Option<Folds>,
    /// The configuration of each system the newest `Declaration` names, by host, where nix's
    /// store holds its derivation.
    pub held: BTreeMap<Name, build::System>,
}

/// Folds the log `reach` reaches, and reads the configurations of the systems its newest
/// `Declaration` names from nix's store at `nix`.
///
/// A log that does not answer is observed as `None`, and a `Declaration` this build cannot read
/// is warned of.
///
/// # Errors
///
/// The log refusing the operator.
pub async fn observe(reach: &Reach, nix: &Path) -> Result<Observed> {
    let log = fold(reach).await?;
    let newest = log.as_ref().and_then(|folds| {
        let borrowed = folds.borrow();
        borrowed.declaration().map(|newest| newest.payload.clone())
    });
    let held = match newest {
        Some(newest) => held(&newest, nix).await,
        None => BTreeMap::new(),
    };
    Ok(Observed { log, held })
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
        let context = format!(
            "failed to read the `Declaration` at offset {}",
            newest.offset
        );
        let error = anyhow::Error::from(error).context(context);
        anstream::eprintln!("warning: {error:?}");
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
