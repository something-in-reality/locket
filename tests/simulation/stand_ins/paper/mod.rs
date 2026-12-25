//! The stand-in of `paper`, which has one desk.

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::providers::{Failures, Provider, answer, bearer, body};

const TOKEN: &str = "paper-token";

/// The desks, each with its sheets.
#[derive(Debug)]
pub struct StandIn {
    pub desks: BTreeMap<String, BTreeMap<String, Value>>,
    requests: Vec<(Method, String)>,
    failures: Failures,
}

impl Default for StandIn {
    fn default() -> StandIn {
        StandIn {
            desks: BTreeMap::from([("desk".to_owned(), BTreeMap::new())]),
            requests: Vec::new(),
            failures: Failures::default(),
        }
    }
}

impl Provider for StandIn {
    fn names(&self) -> &'static [&'static str] {
        &["api.paper.example"]
    }

    fn token(&self) -> String {
        TOKEN.to_owned()
    }

    fn failures(&self) -> &Failures {
        &self.failures
    }

    fn failures_mut(&mut self) -> &mut Failures {
        &mut self.failures
    }

    fn requests(&self) -> &[(Method, String)] {
        &self.requests
    }

    fn resources(&self) -> Vec<String> {
        let sheets = self.desks.values().flat_map(BTreeMap::keys);
        sheets.map(|name| format!("sheet {name}")).collect()
    }

    fn answer(&mut self, request: &http::Request<Bytes>, now: Duration) -> http::Response<Bytes> {
        let error = |status, error: &str| answer(status, &json!({ "error": error }));
        if self.failures.refusal(now).is_some() {
            return error(StatusCode::SERVICE_UNAVAILABLE, "out of ink");
        }
        let path = request.uri().path().trim_start_matches('/').to_owned();
        self.requests.push((request.method().clone(), path.clone()));
        if bearer(request) != Some(TOKEN) {
            return error(StatusCode::UNAUTHORIZED, "who are you");
        }
        let (desk, sheet) = path.split_once('/').unwrap_or((&path, ""));
        let Some(sheets) = self.desks.get_mut(desk) else {
            return error(StatusCode::NOT_FOUND, "no such desk");
        };
        match *request.method() {
            Method::GET => {}
            Method::PUT => drop(sheets.insert(sheet.to_owned(), body(request))),
            Method::DELETE => drop(sheets.remove(sheet)),
            _ => {
                return error(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "sheets are written or burnt",
                );
            }
        }
        answer(StatusCode::OK, &json!(sheets))
    }
}
