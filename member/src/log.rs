//! Opening the log as this member — the at-home rule, in one place: the log
//! host speaks the broker's own loopback socket, the foreign protocol
//! adapted at its home; every other member speaks the same wire across the
//! mesh on the log ALPN.

use anyhow::{Context, Result};
use event_log::{At, Log};

use crate::config::Service;
use crate::mesh::{Endpoint, Roster};

pub async fn open(endpoint: &Endpoint, roster: &Roster, name: &str, log: &Service) -> Result<Log> {
    let at = if log.host == name {
        At::Local(log.addr.to_string())
    } else {
        let broker = roster
            .addr_of(&log.host)
            .with_context(|| format!("log host `{}` is not in the roster", log.host))?;
        At::Mesh(endpoint.clone(), broker)
    };
    Log::open(at).await
}
