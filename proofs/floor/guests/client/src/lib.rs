//! Requests through `wasi:http/client`.

use bytes::Bytes;
use http_body_util::Empty;
use wasip3::http_compat::http_into_wasi_request;

wit_bindgen::generate!({ path: "wit", world: "floor:client/guest" });

struct Client;

export!(Client);

impl Guest for Client {
    async fn fetch(url: String) -> Result<u16, String> {
        let request = http::Request::get(url).body(Empty::<Bytes>::new());
        let request = request.map_err(|error| error.to_string())?;
        let request = http_into_wasi_request(request).map_err(|code| format!("{code:?}"))?;
        let response = wasip3::http::client::send(request).await;
        let response = response.map_err(|code| format!("{code:?}"))?;
        Ok(response.get_status_code())
    }
}
