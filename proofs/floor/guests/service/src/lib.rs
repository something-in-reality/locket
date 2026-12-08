//! A `wasi:http/handler` that answers with a line naming its caller, the middleware's header and
//! the number of requests this instance has answered, followed by the request's body as it
//! streams in.

use std::sync::atomic::{AtomicU32, Ordering};

use bytes::Bytes;
use futures::StreamExt as _;
use http::Response;
use http_body_util::{BodyStream, StreamBody};
use wasip3::http::types::{self, ErrorCode};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

wasip3::http::service::export!(Service);

/// The requests this instance has answered.
static ANSWERED: AtomicU32 = AtomicU32::new(0);

struct Service;

impl wasip3::exports::http::handler::Guest for Service {
    async fn handle(request: types::Request) -> Result<types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let header = |name: &str| {
            let value = request.headers().get(name);
            value.and_then(|value| value.to_str().ok()).unwrap_or("").to_owned()
        };
        let answered = ANSWERED.fetch_add(1, Ordering::Relaxed) + 1;
        let line = format!(
            "caller={} middleware={} answered={answered}\n",
            header("locket-caller"),
            header("x-middleware"),
        );
        let first = futures::stream::iter([Ok(http_body::Frame::data(Bytes::from(line)))]);
        let body = StreamBody::new(first.chain(BodyStream::new(request.into_body())));
        http_into_wasi_response(Response::new(body))
    }
}
