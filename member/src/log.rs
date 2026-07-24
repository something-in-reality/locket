//! Opening the log as this member — the at-home rule, in one place: the log
//! host speaks the broker's own loopback socket, the foreign protocol
//! adapted at its home; every other member speaks the same wire across the
//! mesh on the log ALPN.

use anyhow::{Context, Result};
use event_log::Log;

use crate::config::Service;
use crate::mesh::{Endpoint, Roster};

pub async fn open(endpoint: &Endpoint, roster: &Roster, name: &str, log: &Service) -> Result<Log> {
    if log.host == name {
        Log::open(&log.addr.to_string()).await
    } else {
        let broker = roster
            .addr_of(&log.host)
            .with_context(|| format!("log host `{}` is not in the roster", log.host))?;
        Log::open_mesh(endpoint.clone(), broker).await
    }
}
