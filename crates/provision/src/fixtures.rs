//! What the crate's tests state alike: fields written as JSON, the answers of Cloudflare's and
//! GitHub's APIs, and a Google Cloud project with its hosts and Compute's paths.

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};
use wiremock::ResponseTemplate;

use crate::google_cloud::{Cluster, Host};
use crate::plan::Fields;
use crate::{Declaration, Source};

/// The Google Cloud project of the tests.
pub(crate) const PROJECT: &str = "acme-infra";

/// The cluster of the tests' cloud hosts, `dev`.
pub(crate) fn dev() -> Cluster {
    Cluster {
        name: String::from("dev"),
        id: String::from("8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"),
    }
}

/// Another cluster in the tests' project, `ops`.
pub(crate) fn ops() -> Cluster {
    Cluster {
        name: String::from("ops"),
        id: String::from("ybndrfg8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1u"),
    }
}

/// Returns the description that marks an object as `cluster`'s.
pub(crate) fn mark(cluster: &Cluster) -> String {
    format!("locket {}", cluster.id)
}

/// Returns the fields `value`, an object, holds.
pub(crate) fn given(value: Json) -> Fields<Json> {
    serde_json::from_value(value).expect("fields")
}

/// Returns a Cloudflare answer holding `result`.
pub(crate) fn answer(result: Json) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
    }))
}

/// Returns an answer of 200 with `body`, as GitHub answers.
pub(crate) fn ok(body: Json) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

/// Returns `path` of Compute's API in [`PROJECT`].
pub(crate) fn compute(path: &str) -> String {
    format!("/compute/v1/projects/{PROJECT}/{path}")
}

/// Returns an operation Compute answers done.
pub(crate) fn done() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "kind": "compute#operation", "id": "1", "name": "operation-1", "status": "DONE",
        "progress": 100,
    }))
}

/// Returns the declaration of [`PROJECT`], its resources declared by `hosts` of [`dev`].
pub(crate) fn declared(hosts: Vec<Host>) -> Declaration {
    let project = Source {
        provider: "google-cloud",
        account: PROJECT,
        default: "",
        files: BTreeMap::new(),
    };
    Declaration::new([project])
        .expect("the project")
        .with_hosts(&dev(), hosts)
        .expect("its hosts")
}
