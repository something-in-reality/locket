//! The operator's log standing: provision its read-only broker row. The
//! credential is never stored — `palm status` re-derives it from the seed.

use anyhow::Result;
use event_log::Log;

use crate::Seed;
use crate::seed::identity;

/// Open the log as the broker root, the door a seed-holding ceremony uses: the
/// root password is a derived leaf, so publish and provision never depend on a
/// delivered file or the stock fallback.
pub(crate) async fn root_log(seed: &Seed, cluster: &str) -> Result<Log> {
    let token = identity::log_token(seed, cluster)?;
    Log::open_as(event_log::LOCAL, event_log::ROOT_USER, token.trim()).await
}

/// Provision the operator's read-only reader row against the broker — the
/// ceremony's one act that lets a later `palm status` authenticate off the
/// seed. The broker must be listening; a cluster with no log has no reader to
/// stand.
pub(crate) fn stand(seed: &Seed, cluster: &str) -> Result<()> {
    let token = identity::operator_log_token(seed, cluster)?;
    tokio::runtime::Runtime::new()?.block_on(async {
        root_log(seed, cluster)
            .await?
            .ensure_reader(identity::OPERATOR_LOG_USER, token.trim())
            .await
    })
}
