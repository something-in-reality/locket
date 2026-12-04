//! The apps' HTTP: [`Ingress`], the handler of [`ALPN`](crate::ALPN), and each app's instances
//! that answer its requests.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as Poller, Poll};
use std::time::Instant;

use client::identity::{EndpointId, Report};
use client::{AcceptError, Bytes, Connection, ProtocolHandler};
use http::header::{FORWARDED, HOST, HeaderValue};
use http::{Request, Response, StatusCode};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Limited};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use tokio::sync::watch;
use tokio::time::Sleep;
use wasmtime::component::TaskGroupId;
use wasmtime::{Engine, Store, StoreContextMut};
use wasmtime_wasi_http::handler::{
    ExpirationError, HandlerState, Instance, InstantiationError, Proxy, ProxyHandler, ShouldAccept,
    WorkerExpiration, WorkerState, WorkerStatus,
};
use wasmtime_wasi_http::p3::bindings::ServicePre;
use wasmtime_wasi_http::{ErrorResponse, WasiHttpView};

use crate::state::{Context, State};
use crate::{BODY, RESPONSE};

/// A response's body as the runner sends it.
type Body = UnsyncBoxBody<Bytes, wasmtime_wasi_http::Error>;

/// The apps that answer HTTP, by the host names their ingress states.
pub(crate) type Routes = BTreeMap<String, ProxyHandler<Instances>>;

/// The handler of [`ALPN`](crate::ALPN): each bidirectional stream one HTTP/1.1 connection, each
/// request answered by the app whose ingress names its host.
#[derive(Clone)]
pub(crate) struct Ingress {
    routes: watch::Receiver<Arc<Routes>>,
}

impl std::fmt::Debug for Ingress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<String> = self.routes.borrow().keys().cloned().collect();
        f.debug_struct("Ingress").field("names", &names).finish()
    }
}

impl Ingress {
    /// Returns the handler answering by `routes`, as they are each time a request arrives.
    pub(crate) fn new(routes: watch::Receiver<Arc<Routes>>) -> Ingress {
        Ingress { routes }
    }

    /// Answers `request` from `remote` by the app its host names; with none, `404`.
    async fn answer(&self, mut request: Request<Incoming>, remote: EndpointId) -> Response<Body> {
        let host = request
            .headers()
            .get(HOST)
            .and_then(|host| host.to_str().ok())
            .or_else(|| request.uri().host())
            .map(|host| {
                host.rsplit_once(':')
                    .map_or(host, |(name, _)| name)
                    .to_owned()
            });
        let app = host
            .as_ref()
            .and_then(|host| self.routes.borrow().get(host).cloned());
        let Some(app) = app else {
            return status(StatusCode::NOT_FOUND);
        };
        let headers = request.headers_mut();
        if !headers.contains_key(FORWARDED) {
            let forwarded = HeaderValue::try_from(format!("for=_{remote}"));
            headers.insert(
                FORWARDED,
                forwarded.expect("an endpoint id is a header value"),
            );
        }
        let head = request.method() == http::Method::HEAD;
        let request = request.map(bounded);
        match app.handle((), request).await {
            Ok(response) if head => response.map(|_| empty()),
            Ok(response) => response,
            Err(error) => {
                let app = &app.state().context.name;
                tracing::debug!(%app, error = format_args!("{error:#}"), "request failed");
                status(
                    if let Some(response) = error.downcast_ref::<ErrorResponse>() {
                        response.status()
                    } else if error.is::<ExpirationError>() {
                        StatusCode::GATEWAY_TIMEOUT
                    } else if error.is::<InstantiationError<()>>() {
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    },
                )
            }
        }
    }
}

impl ProtocolHandler for Ingress {
    /// Serves each bidirectional stream of `connection` as one HTTP/1.1 connection, until the
    /// connection closes.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        // A failed `accept_bi` is the connection's end, which closes every stream.
        while let Ok((send, receive)) = connection.accept_bi().await {
            let ingress = self.clone();
            let service = hyper::service::service_fn(move |request| {
                let ingress = ingress.clone();
                async move { Ok::<_, Infallible>(ingress.answer(request, remote).await) }
            });
            let stream = TokioIo::new(tokio::io::join(receive, send));
            tokio::spawn(async move {
                let served = hyper::server::conn::http1::Builder::new()
                    .serve_connection(stream, service)
                    .await;
                if let Err(error) = served {
                    tracing::debug!(%remote, error = %Report::new(&error), "stream ended");
                }
            });
        }
        Ok(())
    }
}

/// Returns `body` as an app reads it: failing past [`BODY`] bytes.
fn bounded<B>(body: B) -> Body
where
    B: hyper::body::Body<Data = Bytes> + Send + 'static,
    wasmtime_wasi_http::Error: From<B::Error>,
{
    use wasmtime_wasi_http::Error;
    // `Limited` boxes the body's own errors beside its `LengthLimitError`.
    Limited::new(body.map_err(Error::from), BODY)
        .map_err(|error| {
            error
                .downcast::<Error>()
                .map_or(Error::HttpRequestBodySize(Some(BODY as u64)), |error| {
                    *error
                })
        })
        .boxed_unsync()
}

/// Returns an empty response of `status`.
fn status(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(empty());
    *response.status_mut() = status;
    response
}

/// Returns an empty body.
fn empty() -> Body {
    http_body_util::Empty::new()
        .map_err(|never| match never {})
        .boxed_unsync()
}

/// How an app's instances that answer requests are made: [`ProxyHandler`]'s state.
pub(crate) struct Instances {
    engine: Engine,
    pre: ServicePre<State>,
    context: Arc<Context>,
}

impl Instances {
    /// Returns the instances of `context`'s app, made from `pre` in `engine`.
    pub(crate) fn new(engine: Engine, pre: ServicePre<State>, context: Arc<Context>) -> Instances {
        Instances {
            engine,
            pre,
            context,
        }
    }
}

impl HandlerState for Instances {
    type StoreData = State;
    type WorkerExpiration = Expiration;
    type WorkerState = Worker;

    async fn instantiate(&self) -> wasmtime::Result<Instance<State, Expiration, Worker>> {
        let mut store = State::store(&self.engine, Arc::clone(&self.context), None);
        let proxy = Proxy::P3(self.pre.instantiate_async(&mut store).await?);
        Ok(Instance {
            store,
            proxy,
            view: <State as WasiHttpView>::http,
            expiration: Expiration {
                deadline: Box::pin(tokio::time::sleep(RESPONSE)),
                start: None,
            },
            state: Worker {
                context: Arc::clone(&self.context),
            },
        })
    }
}

/// One instance's lifetime: one request, so no request sees another's state, given
/// [`RESPONSE`].
pub(crate) struct Worker {
    context: Arc<Context>,
}

impl WorkerState for Worker {
    type StoreData = State;
    type RequestData = ();

    fn should_accept_request(&self, _: usize, total: usize) -> ShouldAccept {
        if total < 1 {
            ShouldAccept::Yes
        } else {
            ShouldAccept::Never
        }
    }

    fn on_request_start(
        &self,
        _: StoreContextMut<'_, State>,
        (): (),
        _: TaskGroupId,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + Sync>> {
        Box::pin(tokio::time::sleep(RESPONSE))
    }

    fn drop(&self, _: Store<State>, result: wasmtime::Result<()>) {
        if let Err(error) = result {
            let app = &self.context.name;
            tracing::warn!(%app, error = format_args!("{error:#}"), "instance ended");
        }
    }
}

/// The deadline of an instance whose app runs without yielding to its event loop: [`RESPONSE`]
/// after the request it is answering started.
pub(crate) struct Expiration {
    deadline: Pin<Box<Sleep>>,
    start: Option<Instant>,
}

impl WorkerExpiration for Expiration {
    fn poll(
        self: Pin<&mut Self>,
        cx: &mut Poller<'_>,
        status: WorkerStatus,
        start: Instant,
    ) -> Poll<()> {
        let this = self.get_mut();
        match status {
            WorkerStatus::Requests => {
                if this.start != Some(start) {
                    this.start = Some(start);
                    this.deadline
                        .as_mut()
                        .reset(tokio::time::Instant::from_std(start + RESPONSE));
                }
                this.deadline.as_mut().poll(cx)
            }
            WorkerStatus::PostReturn | WorkerStatus::Idle => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::Full;

    use super::*;

    /// Returns a body of `length` zero bytes, as hyper hands one.
    fn zeros(
        length: usize,
    ) -> impl hyper::body::Body<Data = Bytes, Error = wasmtime_wasi_http::Error> {
        Full::new(Bytes::from(vec![0; length])).map_err(|never| match never {})
    }

    // A request's body past `BODY` bytes fails as `wasi:http` names it, and one within passes whole.
    #[tokio::test]
    async fn a_request_body_is_bounded() {
        let within = bounded(zeros(BODY)).collect().await;
        assert_eq!(
            within.expect("a body within the bound").to_bytes().len(),
            BODY
        );

        let past = bounded(zeros(BODY + 1)).collect().await;
        assert!(matches!(
            past,
            Err(wasmtime_wasi_http::Error::HttpRequestBodySize(Some(_)))
        ));
    }
}
