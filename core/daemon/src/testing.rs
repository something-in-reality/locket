//! What the crate's tests share: a log's authorizer that admits every endpoint, and an endpoint
//! on loopback.

use identity::{EndpointId, SecretKey};
use std::path::Path;
use std::time::Duration;

use log::Topic;
use log::server::{Role, Server};
use net::Endpoint;

/// A log's authorizer that lets every endpoint append and read, and none follow.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Everyone;

impl log::Authorizer for Everyone {
    fn appends(&self, _: &EndpointId, _: &Topic) -> bool {
        true
    }

    fn reads(&self, _: &EndpointId, _: &Topic) -> bool {
        true
    }

    fn follows(&self, _: &EndpointId) -> bool {
        false
    }

    fn leader(&self, _: &Topic, _: &[u8]) -> Option<EndpointId> {
        None
    }
}

/// Binds an endpoint under the key of `seed` on a loopback network of its own.
pub(crate) async fn endpoint(seed: u8) -> Endpoint {
    let key = SecretKey::from_bytes(&[seed; 32]);
    let network = net::Loopback::default();
    let endpoint = net::Builder::new(key, None).loopback(&network).bind().await;
    endpoint.expect("an endpoint")
}

/// Opens the log's store in `dir` on `endpoint`'s host, admitting every request, runs it, and
/// returns it once it leads the log.
pub(crate) async fn led(dir: &Path, endpoint: &Endpoint) -> Server {
    let server = Server::open(dir, endpoint.id(), Everyone).expect("a log");
    let (running, endpoint) = (server.clone(), endpoint.clone());
    tokio::spawn(async move { running.run(&endpoint, []).await });
    while server.role() != Role::Leader {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    server
}
