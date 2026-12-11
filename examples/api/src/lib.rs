//! `api`: the proofs of `verify:proofs@1` over an axum [`Router`].
//!
//! `/proof/{workload}` answers the steps of the workload's proof: `404` where it has none, `403`
//! where the topic is not granted, and `503` where the log cannot answer now.

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use bindings::exports::wasi::http::handler::Guest;
use locket::Topic;
use locket::schema::{Error, Result};
use tower::ServiceExt as _;
use verify::Proof;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

/// Returns the router of the component's paths.
pub fn router() -> Router {
    Router::new().route("/proof/{workload}", get(steps))
}

/// Answers the steps of `workload`'s proof.
async fn steps(Path(workload): Path<String>) -> std::result::Result<String, StatusCode> {
    match proof(workload).await {
        Ok(Some(proof)) => Ok(format!("{}\n", proof.steps)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(Error::Reject(_)) => Err(StatusCode::FORBIDDEN),
        Err(Error::Retry(_)) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// Returns `workload`'s proof, where it has one.
async fn proof(workload: String) -> Result<Option<Proof>> {
    Topic::<Proof>::open().await?.get(&workload).await
}

/// The component: it exports `wasi:http/handler`.
struct Api;

impl Guest for Api {
    async fn handle(request: Request) -> std::result::Result<Response, ErrorCode> {
        let Ok(response) = router().oneshot(http_from_wasi_request(request)?).await;
        http_into_wasi_response(response)
    }
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Api`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Api;

    wit_bindgen::generate!({
        path: ".",
        world: "verify:api-component/api",
        with: {
            "locket:keyvalue/store@0.1.0": ::locket::keyvalue::store,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
        },
    });

    export!(Api with_types_in self);
}
