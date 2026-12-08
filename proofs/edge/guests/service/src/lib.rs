//! A `wasi:http/handler`. `/big?<n>` is answered with `n` zero bytes in frames of 64 KiB; any
//! other request with a line naming its caller, the HTTP version and the number of requests this
//! instance has answered, followed by the request's body as it streams in.

use std::sync::atomic::{AtomicU32, Ordering};

use bytes::Bytes;
use futures::StreamExt as _;
use http::Response;
use http_body::Frame;
use http_body_util::{BodyExt as _, BodyStream, StreamBody};
use wasip3::http::types::{self, ErrorCode};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

wasip3::http::service::export!(Service);

/// The requests this instance has answered.
static ANSWERED: AtomicU32 = AtomicU32::new(0);

static ZEROS: [u8; 64 * 1024] = [0; 64 * 1024];

struct Service;

impl wasip3::exports::http::handler::Guest for Service {
    async fn handle(request: types::Request) -> Result<types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        if request.uri().path() == "/big" {
            let size: u64 = request
                .uri()
                .query()
                .and_then(|query| query.parse().ok())
                .unwrap_or(0);
            let frames = (0..size).step_by(ZEROS.len()).map(move |sent| {
                let length = (size - sent).min(ZEROS.len() as u64) as usize;
                Ok::<_, ErrorCode>(Frame::data(Bytes::from_static(&ZEROS[..length])))
            });
            let body = StreamBody::new(futures::stream::iter(frames));
            return http_into_wasi_response(Response::new(body.boxed_unsync()));
        }
        let caller = request.headers().get("locket-caller");
        let caller = caller
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let answered = ANSWERED.fetch_add(1, Ordering::Relaxed) + 1;
        let line = format!("caller={caller} answered={answered}\n");
        let first = futures::stream::iter([Ok(Frame::data(Bytes::from(line)))]);
        let body = StreamBody::new(first.chain(BodyStream::new(request.into_body())));
        http_into_wasi_response(Response::new(body))
    }
}
