//! Opening the log as this member — the at-home rule, in one place: the log
//! host speaks the broker's own loopback socket, the foreign protocol
//! adapted at its home.

use anyhow::{Result, bail};
use event_log::{At, Log};

use crate::config::Service;

pub async fn open(name: &str, log: &Service) -> Result<Log> {
    if log.host != name {
        bail!(
            "log host `{}` has no address — every other member dials it over the \
             mesh on the log ALPN, and where the mesh finds it arrives in this \
             member's closure, which is not built yet",
            log.host
        );
    }
    Log::open(At::Local(log.addr.to_string())).await
}
