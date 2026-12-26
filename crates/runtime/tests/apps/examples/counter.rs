//! Counts its visitors, except for those of `/count` and `/panic`.

wit_bindgen::generate!({ world: "test:shop/counter" });

use test::shop::count::{self, Count};
use wasip3::{
    exports::http::handler::Guest,
    http::types::{ErrorCode, Request, Response},
    http_compat::http_into_wasi_response,
};

struct Counter;

wasip3::http::service::export!(Counter);

impl Guest for Counter {
    /// Returns the values of two keys, which are always equal.
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let path = request.get_path_with_query().unwrap_or_default();
        assert_ne!(path, "/panic");
        let visits = ["", "copy"].map(|id| {
            let visits = count::read(id).map_or(0, |count| count.visits);
            if path == "/count" {
                return visits.to_string();
            }
            count::publish(id, Some(Count { visits: visits + 1 }));
            (visits + 1).to_string()
        });
        http_into_wasi_response(http::Response::new(visits.join(" ")))
    }
}
