//! `api`: serves the proofs of `verify:proofs@2` through an axum [`Router`].
//!
//! `run` folds the topic into the instance's table of proofs for as long as the instance runs.
//! `/proof/{workload}` responds with the number of steps in the workload's proof from the table,
//! `404` if the workload has no proof, and `503` until the table has caught up with the topic.

use std::convert::Infallible;
use std::sync::LazyLock;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use bindings::exports::wasi::cli::run;
use bindings::exports::wasi::http::handler;
use locket::Topic;
use locket::schema::database::Table;
use locket::schema::{Error, Result};
use parking_lot::Mutex;
use tower::ServiceExt as _;
use verify::Proof;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

/// Returns the router for the component's paths.
pub fn router() -> Router {
    Router::new().route("/proof/{workload}", get(steps))
}

/// Responds with the number of steps in `workload`'s proof.
async fn steps(Path(workload): Path<String>) -> std::result::Result<String, StatusCode> {
    match proof(&workload) {
        Ok(Some(proof)) => Ok(format!("{}\n", proof.steps)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// The proofs of `verify:proofs@2`, as `run` last folded them.
static PROOFS: LazyLock<Mutex<Table<Proof>>> = LazyLock::new(Mutex::default);

/// Returns `workload`'s proof, if it has one.
///
/// # Errors
///
/// Returns [`Error::Retry`] until the table has caught up with the topic.
fn proof(workload: &str) -> Result<Option<Proof>> {
    let proofs = PROOFS.lock();
    if !proofs.caught_up() {
        return Err(Error::Retry(String::from("the proofs are not read yet")));
    }
    Ok(proofs.get(workload).and_then(|proof| proof.value.clone()))
}

/// Folds `verify:proofs@2` from each key's newest event into [`PROOFS`], at each bookmark.
///
/// # Errors
///
/// Returns the error that ended the subscription.
async fn follow() -> Result<Infallible> {
    let mut followed = Topic::<Proof>::new().follow().await?;
    loop {
        *PROOFS.lock() = followed.table().clone();
        followed.changed().await?;
    }
}

/// The component, which exports `wasi:cli/run` and `wasi:http/handler`.
struct Api;

impl run::Guest for Api {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = follow().await;
        eprintln!("the proofs are not followed: {error}");
        Err(())
    }
}

impl handler::Guest for Api {
    async fn handle(request: Request) -> std::result::Result<Response, ErrorCode> {
        let Ok(response) = router().oneshot(http_from_wasi_request(request)?).await;
        http_into_wasi_response(response)
    }
}

/// The wit-bindgen bindings for the world in `world.wit`, and the exports of [`Api`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Api;

    wit_bindgen::generate!({
        path: ".",
        world: "verify:api-component/api",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:database/database@1.0.0": ::locket::database::database,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:cli/run@0.3.2": generate,
        },
    });

    export!(Api with_types_in self);
}
