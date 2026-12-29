//! An app that answers slowly, panics, or computes without an end.

use std::hint::black_box;

use http::Response;
use wasip3::{
    exports::http::handler::Guest,
    http::types::{self, ErrorCode},
    http_compat::{http_from_wasi_request, http_into_wasi_response},
};

struct Faults;

wasip3::http::service::export!(Faults);

impl Guest for Faults {
    async fn handle(request: types::Request) -> Result<types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let text = request.uri().query().unwrap_or_default().trim_start_matches("text=");
        match text {
            "loop" => loop {
                black_box(());
            },
            "panic" => panic!("the text is `panic`"),
            _ => (0..50_000_000).for_each(|it| _ = black_box(it)),
        }
        let form = "<form><input name=text></form>";
        http_into_wasi_response(Response::new(format!("{form}<output>{text}</output>")))
    }
}
