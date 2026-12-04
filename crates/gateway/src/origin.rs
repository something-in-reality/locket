//! [`Origin`]: a host's apps, as the gateway and the locket's endpoints reach them over [`ALPN`].

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;

use app::{App, Caller};
use futures_util::FutureExt as _;
use http::header::FORWARDED;
use http::{Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use identity::{EndpointId, Report};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use tracing::debug;

use crate::{ALPN, Body, Handler, Trusted, answer, boxed, domain};

/// A host's apps, each at its domain: the [`ProtocolHandler`] of [`ALPN`], and the gateway's way
/// to an app on its own host.
///
/// A request goes to the app at the domain it names. Its caller is the client a trusted endpoint
/// names in `Forwarded: for="<address>"`, as the gateway writes it, or else the endpoint itself.
#[derive(Clone)]
pub struct Origin {
    apps: Arc<BTreeMap<String, Handler>>,
    trusted: Trusted,
}

impl fmt::Debug for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let domains: Vec<_> = self.apps.keys().collect();
        f.debug_struct("Origin")
            .field("apps", &domains)
            .finish_non_exhaustive()
    }
}

impl Origin {
    /// Returns the origin of `apps`, each answering at its domain, which takes the client a
    /// request names from the endpoints `trusted` accepts.
    pub fn new(
        apps: BTreeMap<String, Handler>,
        trusted: impl Fn(&EndpointId) -> bool + Send + Sync + 'static,
    ) -> Origin {
        Origin {
            apps: Arc::new(apps),
            trusted: Arc::new(trusted),
        }
    }

    /// Answers `request` from `caller` by the app at the domain it names; with none there, `404`.
    pub(crate) async fn handle(
        &self,
        request: Request<Incoming>,
        caller: Caller,
    ) -> Response<Body> {
        let domain = domain(&request);
        match domain.and_then(|domain| self.apps.get(domain)) {
            Some(app) => app(request, caller).await,
            None => answer(
                StatusCode::NOT_FOUND,
                format!("no app at `{}`", domain.unwrap_or_default()),
            ),
        }
    }

    /// Returns who sent `request` over a connection from `remote`.
    fn caller(&self, remote: EndpointId, request: &Request<Incoming>) -> Caller {
        let forwarded = || Caller::from_forwarded(request.headers().get(FORWARDED)?);
        match (self.trusted)(&remote).then(forwarded).flatten() {
            Some(client @ Caller::Client(_)) => client,
            _ => Caller::Endpoint(remote),
        }
    }
}

impl ProtocolHandler for Origin {
    /// Serves each bidirectional stream of `connection` as one HTTP/1.1 connection, until the
    /// connection closes.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        // A failed `accept_bi` is the connection's end, which closes every stream.
        while let Ok((send, receive)) = connection.accept_bi().await {
            let origin = self.clone();
            let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                let origin = origin.clone();
                async move {
                    let caller = origin.caller(remote, &request);
                    Ok::<_, Infallible>(origin.handle(request, caller).await)
                }
            });
            let stream = TokioIo::new(tokio::io::join(receive, send));
            tokio::spawn(async move {
                let served = hyper::server::conn::http1::Builder::new()
                    .serve_connection(stream, service)
                    .await;
                if let Err(error) = served {
                    debug!(%remote, error = %Report::new(&error), "stream of {ALPN:?} ended");
                }
            });
        }
        Ok(())
    }
}

/// Returns the [`Handler`] of `app`: its response, or the status of what refused the request.
pub fn app(app: App) -> Handler {
    Arc::new(move |request, caller| {
        let app = app.clone();
        async move {
            let refused = match app.handle(request, caller).await {
                Ok(response) => return response.map(boxed),
                Err(error) => error,
            };
            let status = match &refused {
                app::Error::Refused { status } => *status,
                app::Error::Expired { .. } => StatusCode::GATEWAY_TIMEOUT,
                app::Error::Instantiate { .. } => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            debug!(app = %app.name(), error = %Report::new(&refused), "request refused");
            answer(status, refused.to_string())
        }
        .boxed()
    })
}

/// Returns the [`Handler`] of an app that failed to load: `503`, with `why`.
pub fn unloaded(why: String) -> Handler {
    Arc::new(move |_, _| {
        let why = why.clone();
        async move { answer(StatusCode::SERVICE_UNAVAILABLE, why) }.boxed()
    })
}
