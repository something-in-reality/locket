//! `api`: the proofs of `verify:proofs@1` over an axum [`Router`].
//!
//! `run` folds the topic into the instance's table of proofs for as long as the instance runs.
//! `/proof/{workload}` answers the steps of the workload's proof from the table: `404` where it
//! has none, and `503` until the table holds the topic as it stood.

use std::convert::Infallible;
use std::sync::{LazyLock, Mutex, PoisonError};

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use bindings::exports::wasi::cli::run;
use bindings::exports::wasi::http::handler;
use locket::Topic;
use locket::schema::log::{Start, Table};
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
    match proof(&workload) {
        Ok(Some(proof)) => Ok(format!("{}\n", proof.steps)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// The proofs of `verify:proofs@1`, as `run` last folded them.
static PROOFS: LazyLock<Mutex<Table<Proof>>> = LazyLock::new(Mutex::default);

/// Returns `workload`'s proof, where it has one.
///
/// # Errors
///
/// Returns [`Error::Retry`] until the table holds the topic as it stood.
fn proof(workload: &str) -> Result<Option<Proof>> {
    let proofs = PROOFS.lock().unwrap_or_else(PoisonError::into_inner);
    if !proofs.caught_up() {
        return Err(Error::Retry(String::from("the proofs are not read yet")));
    }
    Ok(proofs.get(workload).and_then(|proof| proof.value.clone()))
}

/// Folds `verify:proofs@1` from each key's newest event into [`PROOFS`], at each bookmark.
///
/// # Errors
///
/// Returns the error that ended the subscription.
async fn follow() -> Result<Infallible> {
    let mut subscription = Topic::<Proof>::new().subscribe(Start::Newest).await?;
    let mut table = Table::default();
    loop {
        subscription.changed(&mut table).await?;
        *PROOFS.lock().unwrap_or_else(PoisonError::into_inner) = table.clone();
    }
}

/// The component: it exports `wasi:cli/run` and `wasi:http/handler`.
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

/// wit-bindgen's bindings of the world in `world.wit`, and the exports of [`Api`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Api;

    wit_bindgen::generate!({
        path: ".",
        world: "verify:api-component/api",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:log/log@1.0.0": ::locket::log::log,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:cli/run@0.3.2": generate,
        },
    });

    export!(Api with_types_in self);
}
