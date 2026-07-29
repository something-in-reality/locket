//! Opening the log as this daemon — the at-home rule in one place: the log
//! host speaks the broker's own loopback socket, every other member the same
//! wire over the mesh. Patient: the log is the one thing a member cannot
//! converge without, so absence is waited out, never died on.

use std::time::Duration;

use anyhow::anyhow;
use belmont_log::{At, Log};
use mesh::endpoint::EndpointAddr;
use mesh::{Endpoint, EndpointId};
use tracing::warn;

/// How long a failed round waits before asking again.
const RETRY: Duration = Duration::from_secs(5);

/// One connection to the broker, waited for as long as it takes: loopback at
/// the log's home — the broker is a unit beside this one, racing this open —
/// and the mesh everywhere else, each named host tried in order.
///
/// A genesis log host never returns from here: its broker arrives only with
/// its first closure, which is in the pool, and realising a pool closure with
/// no log to read is the seam `image/` fills (claude/049 "Genesis").
pub async fn open(endpoint: &Endpoint, at_home: bool, hosts: &[EndpointId]) -> Log {
    loop {
        let outcome = if at_home {
            Log::open(At::Local(belmont_log::LOCAL.into())).await
        } else {
            let mut outcome = Err(anyhow!("no log host to dial"));
            for id in hosts {
                outcome = Log::open(At::Mesh(endpoint.clone(), EndpointAddr::new(*id))).await;
                if outcome.is_ok() {
                    break;
                }
            }
            outcome
        };
        match outcome {
            Ok(log) => return log,
            Err(e) => {
                warn!(error = format!("{e:#}"), "the log is not answering yet");
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}
