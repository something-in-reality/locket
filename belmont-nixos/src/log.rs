//! Opening the log as this daemon — the at-home rule in one place: the log
//! host speaks the broker's own loopback socket, every other member the same
//! wire over the mesh. Patient: the log is the one thing a member cannot
//! converge without, so absence is waited out, never died on.
//!
//! What this host presents is derived from its credential at each dial. At
//! home that is the broker's root, whose credential is a leaf of this very
//! host's root and nobody else's; away it is this member's own account,
//! which the seed-holder provisioned under the same family.

use std::time::Duration;

use anyhow::anyhow;
use belmont_log::{At, Log, ROOT_USER, credential};
use mesh::endpoint::EndpointAddr;
use mesh::{Endpoint, EndpointId};
use protocol::HostRoot;
use tracing::warn;

/// How long a failed round waits before asking again.
const RETRY: Duration = Duration::from_secs(5);

/// Who this daemon dials the log as: the two fields of its credential the
/// log's derivation family reads. Borrowed, so a duty holding its own copies
/// dials without another clone of the root.
#[derive(Clone, Copy)]
pub struct Member<'a> {
    pub host: &'a str,
    pub root: &'a HostRoot,
}

/// One connection to the broker, waited for as long as it takes: loopback at
/// the log's home — the broker is a unit beside this one, racing this open —
/// and the mesh everywhere else, each named host tried in order.
///
/// A genesis log host reaches here with its broker already beside it: the
/// machine boots into the pool's closure and `crate::genesis` has settled
/// ownership before this open is asked for, so the wait below is the same
/// unit race as every other boot.
pub async fn open(
    endpoint: &Endpoint,
    at_home: bool,
    hosts: &[EndpointId],
    member: Member<'_>,
) -> Log {
    loop {
        let outcome = if at_home {
            Log::open(
                At::Local(belmont_log::LOCAL.into()),
                ROOT_USER,
                &credential::root(member.root),
            )
            .await
        } else {
            let user = credential::user(member.host);
            let secret = credential::member(member.root);
            let mut outcome = Err(anyhow!("no log host to dial"));
            for id in hosts {
                outcome = Log::open(
                    At::Mesh(endpoint.clone(), EndpointAddr::new(*id)),
                    &user,
                    &secret,
                )
                .await;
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
