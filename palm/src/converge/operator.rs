//! The operator's log session: the broker root a seed-holding ceremony opens
//! as. The credential is never stored — it is a derived leaf, re-derived each
//! invocation.

use anyhow::Result;
use event_log::{At, Log};

use crate::Seed;
use crate::seed::identity;

/// Open the log as the broker root, the session a seed-holding ceremony acts
/// through: the root password is a derived leaf, so publish and provision
/// never depend on a delivered file or the stock fallback.
pub(crate) async fn root_log(seed: &Seed, cluster: &str) -> Result<Log> {
    let token = identity::log_token(seed, cluster)?;
    Log::open_as(
        At::Local(event_log::LOCAL.to_string()),
        event_log::ROOT_USER,
        token.trim(),
    )
    .await
}
