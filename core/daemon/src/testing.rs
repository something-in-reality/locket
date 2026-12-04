//! What the crate's tests share: a log's authorizer that admits every endpoint, and an endpoint
//! on loopback.

use identity::{EndpointId, SecretKey};
use log::{Follower, Topic};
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

    fn follows(&self, _: &EndpointId) -> Option<Follower> {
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
