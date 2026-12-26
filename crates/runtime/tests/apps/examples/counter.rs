//! Counts its visitors.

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
    async fn handle(_: Request) -> Result<Response, ErrorCode> {
        let visits = count::read(String::new()).await.map_or(0, |count| count.visits) + 1;
        count::publish("", Some(Count { visits }));
        http_into_wasi_response(http::Response::new(visits.to_string()))
    }
}
