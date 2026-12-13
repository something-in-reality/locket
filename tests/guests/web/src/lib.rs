//! Exports `wasi:http/handler`, which responds to each request with its path.

use wasip3::http::types::{ErrorCode, Fields, Request, Response};
use wasip3::{wit_bindgen, wit_future, wit_stream};

wasip3::http::service::export!(Web);

struct Web;

impl wasip3::exports::http::handler::Guest for Web {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let path = request.get_path_with_query().unwrap_or_default();
        let (mut body, contents) = wit_stream::new();
        let (end, ended) = wit_future::new(|| Ok(None));
        let (response, _) = Response::new(Fields::new(), Some(contents), ended);
        drop(end);
        wit_bindgen::spawn_local(async move {
            drop(body.write_all(path.into_bytes()).await);
        });
        Ok(response)
    }
}
