//! Exports `wasi:http/handler`: answers each request with the value of its header
//! `locket-principal`, which the kernel sets.

use wasip3::http::types::{ErrorCode, Fields, Request, Response};
use wasip3::{wit_bindgen, wit_future, wit_stream};

wasip3::http::service::export!(Web);

struct Web;

impl wasip3::exports::http::handler::Guest for Web {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let principal = request.get_headers().get("locket-principal");
        let principal = principal.into_iter().next().unwrap_or_default();
        let (mut body, contents) = wit_stream::new();
        let (end, ended) = wit_future::new(|| Ok(None));
        let (response, _) = Response::new(Fields::new(), Some(contents), ended);
        drop(end);
        wit_bindgen::spawn_local(async move {
            drop(body.write_all(principal).await);
        });
        Ok(response)
    }
}
