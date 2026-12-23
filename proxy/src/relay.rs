//! The relay's access check: iroh-relay asks, by HTTP on a loopback port, whether an endpoint may use it.

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};

use crate::io::OWN;
use crate::tcp::Listener;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use locket::schema::declaration::Declaration;
use locket::schema::identity::EndpointId;
use wasip3::sockets::types::ErrorCode;

use crate::state;
use crate::web::{Body, status};

/// The setting that holds the port of the access check.
pub(crate) const RELAY_ACCESS: &str = "relay-access";

/// The field in which iroh-relay names the endpoint it asks about.
const ENDPOINT: &str = "x-iroh-endpoint-id";

pub(crate) fn listen(port: u16) -> Result<(), ErrorCode> {
    let listener = Listener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    listener.serve(&OWN, |connection| async move {
        let service = service_fn(|request| async move { Ok::<_, Infallible>(check(&request)) });
        let served = http1::Builder::new().serve_connection(TokioIo::new(connection), service);
        if let Err(error) = served.await {
            eprintln!("an access check of the relay ended: {error}");
        }
    });
    Ok(())
}

/// Returns the answer to `request`: `200 true` for an endpoint that is [`admitted`], and `403` otherwise.
fn check(request: &Request<Incoming>) -> Response<Body> {
    let endpoint = request.headers().get(ENDPOINT);
    let endpoint = endpoint.and_then(|endpoint| endpoint.to_str().ok()?.trim().parse().ok());
    let locket = match locket::setting(locket::schema::setting::LOCKET_ID) {
        Ok(locket) => locket,
        Err(error) => {
            eprintln!("failed to answer an access check of the relay: {error}");
            return status(StatusCode::FORBIDDEN);
        }
    };
    let served = state::served();
    let declaration = served.as_ref().map(|served| &*served.declaration);
    match endpoint {
        Some(endpoint) if admitted(endpoint, locket, declaration) => {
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
    use locket::schema::test::{CLOUD, LOCKET, declaration, root};

    use super::*;

    #[test]
    fn the_relay_admits_the_lockets_key_and_each_host() {
        let declaration = declaration();
        let [locket, stranger] = [0, 1].map(|seed| root(seed).child(&LOCKET).id().into());
        let cloud = declaration.hosts[&CLOUD].id.into();
        let admitted = |endpoint| admitted(endpoint, locket, Some(&declaration));
        assert!(admitted(locket) && admitted(cloud));
        assert!(!admitted(stranger));
    }
}
