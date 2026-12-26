//! What a locket needs from vendors: machines and a storage in Google Cloud, and records at Cloudflare.
//!
//! The present resources are read each time, so nothing about them is stored.

pub(crate) mod cloudflare;
pub(crate) mod google_cloud;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use anyhow::{Result, ensure};
use locket_core::{Address, App, Argument, Declared};
use reqwest::{Method, StatusCode, header::CONTENT_TYPE};
use serde_json::{Value, json};

/// Sends a request with JSON, or without a body if it is null, and returns the answer.
///
/// [`account`] uses the network, and a test answers from memory.
pub(crate) trait Send: AsyncFn(Method, &str, &Value) -> Result<(StatusCode, Value)> {}
impl<F: AsyncFn(Method, &str, &Value) -> Result<(StatusCode, Value)>> Send for F {}

/// An account at a vendor.
pub(crate) struct Account<'a, S> {
    pub(crate) send: S,
    /// Whether changes are printed and not made.
    pub(crate) shows: bool,
    pub(crate) print: &'a dyn Fn(String),
}

/// Returns the account with `token`, whose changes are printed to the standard output.
pub(crate) fn account(token: String, shows: bool) -> Account<'static, impl Send> {
    let client = reqwest::Client::new();
    let send = async move |method: Method, url: &str, body: &Value| {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let request = client.request(method, url).bearer_auth(&token).body(body);
        let response = request.header(CONTENT_TYPE, "application/json").send().await?;
        let (status, text) = (response.status(), response.text().await?);
        Ok((status, serde_json::from_str(&text).unwrap_or(text.into())))
    };
    Account { send, shows, print: &|line| println!("{line}") }
}

impl<S: Send> Account<'_, S> {
    /// Returns a resource, or null if it does not exist.
    async fn get(&self, url: &str) -> Result<Value> {
        let (status, mut answer) = (self.send)(Method::GET, url, &Value::Null).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(Value::Null);
        }
        ensure!(status.is_success(), "{url}: {status}: {answer}");
        // Cloudflare puts it into an envelope.
        Ok(answer.get_mut("result").map(Value::take).unwrap_or(answer))
    }

    // r[provider.diff]
    /// Prints a change, and makes it.
    async fn change(&self, line: String, method: Method, url: &str, body: &Value) -> Result<()> {
        (self.print)(line);
        if self.shows {
            return Ok(());
        }
        let (mut status, mut answer) = (self.send)(method, url, body).await?;
        // Compute Engine answers before it has made the change.
        while answer["kind"] == "compute#operation" && answer["status"] != "DONE" {
            let url = format!("{}/wait", answer["selfLink"].as_str().unwrap_or_default());
            (status, answer) = (self.send)(Method::POST, &url, &Value::Null).await?;
        }
        let is_made = status.is_success() && answer["error"].is_null();
        ensure!(is_made, "{url}: {status}: {answer}");
        Ok(())
    }

    /// Makes the resource at `url` by a request to its `collection`, if there is none.
    async fn make(&self, name: &str, url: &str, collection: &str, body: &Value) -> Result<()> {
        if !self.get(url).await?.is_null() {
            return Ok(());
        }
        self.change(format!("+ {name}"), Method::POST, collection, body).await
    }

    /// Changes the resource at `url` unless it has the fields of `body`.
    async fn set(&self, name: &str, method: Method, url: &str, body: &Value) -> Result<()> {
        if contains(&self.get(url).await?, body) {
            return Ok(());
        }
        self.change(format!("~ {name}"), method, url, body).await
    }
}

/// Returns whether `present` has the fields of `desired`. The order of a list does not matter.
fn contains(present: &Value, desired: &Value) -> bool {
    match (present, desired) {
        (_, Value::Object(all)) => all.iter().all(|(name, it)| contains(&present[name], it)),
        (Value::Array(now), Value::Array(all)) => {
            now.len() == all.len() && all.iter().all(|it| now.iter().any(|now| contains(now, it)))
        }
        _ => present == desired,
    }
}

/// Returns the records of the apps, which are `proxied`, and those of `modules`, as the API of Cloudflare names their fields.
///
/// One without a type has the addresses of the public hosts.
pub(crate) fn records(declared: &Declared, modules: &[Value], hosts: &[Address]) -> Vec<Value> {
    let name = |app: &App| match app.arguments.get("address") {
        Some(Argument::Setting(address)) => Some(address.split('/').next()?.to_owned()),
        _ => None,
    };
    let names: BTreeSet<_> = declared.apps.values().filter_map(name).collect();
    let names = names.iter().filter(|name| name.rsplit('.').next() != Some("localhost"));
    let apps = names.map(|name| json!({ "name": name, "proxied": true }));
    let (mut records, addresses): (Vec<_>, Vec<_>) =
        apps.chain(modules.iter().cloned()).partition(|record| record["type"].is_string());
    for host in hosts {
        for (ty, address) in [("A", &host.ipv4), ("AAAA", &host.ipv6)] {
            records.extend(addresses.iter().filter(|_| address.is_some()).map(|record| {
                json!({ "name": record["name"], "proxied": record["proxied"] == true, "type": ty,
                    "content": address, "ttl": 1 })
            }));
        }
    }
    records
}

/// Returns a record as a line of text.
pub(crate) fn line(record: &Value) -> String {
    let field = |name| record[name].as_str().unwrap_or_default();
    format!("{} {} {}", field("name"), field("type"), field("content"))
}
