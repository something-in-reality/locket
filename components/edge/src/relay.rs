//! The relay's access check: iroh-relay asks, by HTTP on a port of its host's loopback address,
//! the setting [`RELAY_ACCESS`], whether an endpoint may use it; the edge admits the locket's key
//! and each host of the newest declaration.

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};

use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use locket::schema::declaration::Declaration;
use locket::schema::identity::EndpointId;
use locket::tcp::Listener;
use wasip3::sockets::types::ErrorCode;

use crate::io::Hyper;
use crate::state;
use crate::web::{Body, status};

/// The setting that holds the port of the access check.
pub(crate) const RELAY_ACCESS: &str = "relay-access";

/// The field in which iroh-relay names the endpoint it asks about.
const ENDPOINT: &str = "x-iroh-endpoint-id";

/// Listens on `port` of the loopback address, and answers each access check.
///
/// # Errors
///
/// Returns the error of `wasi:sockets` if the port cannot be listened on.
pub(crate) fn listen(port: u16) -> Result<(), ErrorCode> {
    let mut listener = Listener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    wit_bindgen::spawn_local(async move {
        while let Some(connection) = listener.accept().await {
            wit_bindgen::spawn_local(async move {
                let service =
                    service_fn(|request| async move { Ok::<_, Infallible>(check(&request)) });
                let served =
                    http1::Builder::new().serve_connection(Hyper::new(connection), service);
                if let Err(error) = served.await {
                    eprintln!("an access check of the relay ended: {error}");
                }
            });
        }
    });
    Ok(())
}

/// Returns the answer to the access check `request`: `200 true` for an endpoint
/// [`admitted`], `403` otherwise.
fn check(request: &Request<Incoming>) -> Response<Body> {
    let endpoint = request.headers().get(ENDPOINT);
    let endpoint = endpoint.and_then(|endpoint| endpoint.to_str().ok()?.trim().parse().ok());
    let locket = locket::optional_setting::<String>(locket::schema::setting::LOCKET_ID);
    let locket = locket.ok().flatten().and_then(|locket| locket.parse().ok());
    let served = state::served();
    let declaration = served.as_ref().map(|served| &*served.declaration);
    match (endpoint, locket) {
        (Some(endpoint), Some(locket)) if admitted(endpoint, locket, declaration) => {
            let body = Full::new("true".into()).map_err(|never| match never {});
            Response::new(body.boxed_unsync())
        }
        _ => status(StatusCode::FORBIDDEN),
    }
}

/// Returns whether `endpoint` may use the relay: it is `locket`, the locket's key, or a host of
/// `declaration`.
pub(crate) fn admitted(
    endpoint: EndpointId,
    locket: EndpointId,
    declaration: Option<&Declaration>,
) -> bool {
    let hosts = declaration
        .into_iter()
        .flat_map(|declaration| declaration.hosts.values());
    endpoint == locket
        || hosts
            .map(|host| EndpointId::from(host.id))
            .any(|id| id == endpoint)
}

#[cfg(test)]
mod tests {
    use locket::schema::test::{CLOUD, declaration, root};

    use super::*;

    #[test]
    fn the_relay_admits_the_lockets_key_and_each_host() {
        let declaration = declaration();
        let locket = EndpointId::from(root(0).child(&locket::schema::test::LOCKET).id());
        let cloud = EndpointId::from(declaration.hosts[&CLOUD].id);
        let stranger = EndpointId::from(root(1).child(&locket::schema::test::LOCKET).id());
        assert!(admitted(locket, locket, Some(&declaration)));
        assert!(admitted(cloud, locket, Some(&declaration)));
        assert!(!admitted(cloud, locket, None));
        assert!(!admitted(stranger, locket, Some(&declaration)));
    }
}
