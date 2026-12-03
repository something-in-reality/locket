//! What the crate's tests state alike: fields written as JSON, the answers of Cloudflare's and
//! GitHub's APIs, and a Google Cloud project with its hosts and Compute's paths.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value as Json, json};
use toml::Table;
use wiremock::ResponseTemplate;

use crate::Declared;
use crate::google_cloud::{Host, Locket};
use crate::plan::Fields;

/// Returns the accounts of the files `(provider, account, text)`, as the declaration holds them.
pub(crate) fn accounts<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
) -> BTreeMap<(String, String), Table> {
    files
        .into_iter()
        .map(|(provider, account, text)| {
            let table = text.parse().expect("an account's TOML");
            ((provider.to_owned(), account.to_owned()), table)
        })
        .collect()
}

/// The Google Cloud project of the tests.
pub(crate) const PROJECT: &str = "acme-infra";

/// The locket of the tests' cloud hosts, `dev`, of a chain with `ops`.
pub(crate) fn dev() -> Locket {
    Locket {
        name: String::from("dev"),
        id: String::from("8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"),
        chain: BTreeSet::from([ops().id]),
    }
}

/// Another locket of `dev`'s chain in the tests' project, `ops`.
pub(crate) fn ops() -> Locket {
    Locket {
        name: String::from("ops"),
        id: String::from("ybndrfg8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1u"),
        chain: BTreeSet::from([String::from(
            "8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34",
        )]),
    }
}

/// Returns the description that marks an object as `locket`'s.
pub(crate) fn mark(locket: &Locket) -> String {
    crate::mark::locket(&locket.id)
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
pub(crate) fn declared(hosts: Vec<Host>) -> Declared {
    Declared::new(&accounts([("google-cloud", PROJECT, "")]))
        .expect("the project")
        .with_hosts(&dev(), hosts)
        .expect("its hosts")
}
