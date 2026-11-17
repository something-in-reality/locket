//! [`Pass`]: one reconciliation over every kind a provider holds, in dependency order.

use crate::resource::{Api, Change, Resource, plan};
use crate::{Error, Mode, Result};

/// One pass. Each kind is observed and planned; under [`Mode::Apply`] its plan is applied, the
/// kind is observed again, and the second plan must be empty. Each change is a `tracing` event and
/// a line of the pass's changes.
pub(crate) struct Pass {
    mode: Mode,
    changes: Vec<String>,
}

impl Pass {
    /// Returns a pass that runs in `mode`.
    pub(crate) fn new(mode: Mode) -> Self {
        Self {
            mode,
            changes: Vec::new(),
        }
    }

    /// Brings the kind's objects in `api` to `declared` and returns the objects the API then holds,
    /// whose ids a dependent kind's `Api` holds. Under [`Mode::Plan`] they are the objects observed
    /// before the plan.
    pub(crate) async fn reconcile<R: Resource, A: Api<R>>(
        &mut self,
        api: &A,
        declared: &[R::Declared],
    ) -> Result<Vec<R::Observed>> {
        let observed = api.list().await?;
        let changes = plan::<R>(declared, &observed)?;
        if self.mode == Mode::Plan || changes.is_empty() {
            for change in &changes {
                tracing::info!(%change, "planned");
                self.changes.push(change.to_string());
            }
            return Ok(observed);
        }

        for change in changes {
            match &change {
                Change::Create(declared) => api.create(declared).await?,
                Change::Update {
                    declared, observed, ..
                } => api.update(observed, declared).await?,
                Change::Delete(observed) => api.delete(observed).await?,
            }
            tracing::info!(%change, "applied");
            self.changes.push(change.to_string());
        }

        let observed = api.list().await?;
        let remaining: Vec<String> = plan::<R>(declared, &observed)?
            .iter()
            .map(ToString::to_string)
            .collect();
        if remaining.is_empty() {
            Ok(observed)
        } else {
            Err(Error::Convergence {
                kind: R::NAME,
                changes: remaining.join("\n"),
            })
        }
    }
}

impl From<Pass> for Vec<String> {
    fn from(pass: Pass) -> Self {
        pass.changes
    }
}
