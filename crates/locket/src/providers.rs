//! What a locket needs from vendors: machines and a storage in Google Cloud, and records at Cloudflare.
//!
//! The present resources are read each time, so nothing about them is stored.

mod cloudflare;
pub(crate) mod google_cloud;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, path::Path};

use anyhow::{Result, bail, ensure};
use http::{Method, Request, StatusCode, Uri, header};
use locket_core::{Address, Argument, Declared, HostName, Key, Log, SecretKey};
use locket_runtime::Outside;
use locket_web::is_private;
use serde_json::{Value, json};

use crate::{host::web::Internet, key, nix::Configuration};

/// Makes the storage of the log and the machines, or prints what would change.
pub(crate) async fn machines(key: &SecretKey, of: &Configuration, shows: bool) -> Result<()> {
    let Some(project) = &of.google_cloud else { return Ok(()) };
    let token = google_cloud::token(&secret("google-cloud.secret", key)?).await?;
    google_cloud::apply(&account(&token, shows)?, project, of, key).await
}

/// Returns the account at Cloudflare, if there is a token.
pub(crate) fn cloudflare(key: &SecretKey, shows: bool) -> Result<Option<Account<Internet>>> {
    let is_there = Path::new(cloudflare::SECRET).exists();
    let token = is_there.then(|| secret(cloudflare::SECRET, key)).transpose()?;
    token.map(|token| account(&token, shows)).transpose()
}

/// Makes the records of the apps and of `modules`, or prints what would change.
///
/// Without an account, it prints the records.
pub(crate) async fn names(
    account: Option<Account<impl Outside>>,
    log: &impl Log,
    next: &Declared,
    modules: &[Value],
) -> Result<()> {
    let keys = next.public.iter().map(|host| Key::of::<Address>(&host.to_string()));
    let events = log.read(&keys.collect::<Vec<_>>(), None).await.events;
    let address = |host: &HostName| {
        events.iter().find(|event| event.key.id() == host.to_string())?.decode::<Address>().ok()?
    };
    let hosts: Vec<_> = next.public.iter().filter_map(address).collect();
    let records = records(next, modules, &hosts);
    let Some(account) = account else {
        records.iter().map(line).for_each(|line| println!("  {line}"));
        return Ok(());
    };
    // Without it, the records of the host would be deleted.
    if let Some(host) = next.public.iter().find(|host| address(host).is_none()) {
        bail!("the public host `{host}` has no address yet: run `locket deploy` again");
    }
    cloudflare::apply(&account, &records).await
}

fn secret(file: &str, key: &SecretKey) -> Result<String> {
    Ok(String::from_utf8(key::unseal(Path::new(file), file, key)?)?.trim().to_owned())
}

/// An account at a vendor.
pub(crate) struct Account<O> {
    /// The network. A test answers from memory.
    outside: O,
    authorization: String,
    /// Whether changes are printed and not made.
    shows: bool,
}

fn account(token: &str, shows: bool) -> Result<Account<Internet>> {
    Ok(Account { outside: Internet::new()?, authorization: format!("Bearer {token}"), shows })
}

impl<O: Outside> Account<O> {
    /// Returns a resource, or null if it does not exist.
    async fn get(&self, url: &str) -> Result<Value> {
        self.call(Method::GET, url, &Value::Null).await
    }

    /// Sends a request with JSON, or without a body if it is null, and returns the answer when what it asks for is done.
    async fn call(&self, method: Method, url: &str, body: &Value) -> Result<Value> {
        let request = Request::builder().method(&method).uri(url);
        let request = request.header(header::AUTHORIZATION, &self.authorization);
        let request = request.header(header::CONTENT_TYPE, "application/json");
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let response = self.outside.send(request.body(body.into())?).await?;
        if response.status() == StatusCode::NOT_FOUND && method == Method::GET {
            return Ok(Value::Null);
        }
        let mut answer = serde_json::from_slice(response.body()).unwrap_or(Value::Null);
        let status = response.status();
        ensure!(status.is_success() && answer["error"].is_null(), "{url}: {status}: {answer}");
        if answer["kind"] == "compute#operation" && answer["status"] != "DONE" {
            let url = format!("{}/wait", answer["selfLink"].as_str().unwrap_or_default());
            return Box::pin(self.call(Method::POST, &url, &Value::Null)).await;
        }
        // Cloudflare puts a resource into an envelope.
        Ok(answer.get_mut("result").map(Value::take).unwrap_or(answer))
    }

    // r[provider.diff]
    /// Prints a change, and makes it.
    async fn change(&self, line: &str, method: Method, url: &str, body: &Value) -> Result<()> {
        println!("{line}");
        if self.shows { Ok(()) } else { self.call(method, url, body).await.map(drop) }
    }

    /// Returns the resource `id` of a `collection`, and makes it if there is none.
    async fn make(&self, collection: &str, id: &str, body: &Value) -> Result<Value> {
        let url = format!("{}/{id}", collection.split('?').next().unwrap_or_default());
        if self.get(&url).await?.is_null() {
            let kind = url.rsplit('/').nth(1).unwrap_or_default();
            self.change(&format!("+ {kind} {id}"), Method::POST, collection, body).await?;
        }
        self.get(&url).await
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

/// Returns the records of the addresses of apps and services, which are `proxied`, and those of `modules`.
///
/// One of a module without a type has the addresses of the public hosts, and its name is not proxied.
fn records(declared: &Declared, modules: &[Value], hosts: &[Address]) -> Vec<Value> {
    let apps = declared.apps.values().filter_map(|app| app.arguments.get("address"));
    let apps = apps.filter_map(|it| if let Argument::Setting(it) = it { Some(it) } else { None });
    let urls = apps.chain(declared.services.keys()).map(|it| format!("http://{it}").parse::<Uri>());
    let urls = urls.flatten().filter(|url| !is_private(url));
    let names = urls.filter_map(|url| Some((url.host()?.to_owned(), true)));
    let (mut records, others): (Vec<_>, Vec<_>) =
        modules.iter().cloned().partition(|record| record["type"].is_string());
    let others =
        others.iter().filter_map(|record| Some((record["name"].as_str()?.to_owned(), false)));
    for (name, proxied) in names.chain(others).collect::<BTreeMap<_, _>>() {
        let addresses = hosts.iter().flat_map(|it| [("A", &it.ipv4), ("AAAA", &it.ipv6)]);
        records.extend(addresses.filter(|(_, address)| address.is_some()).map(|(ty, address)| {
            json!({ "name": name, "type": ty, "content": address, "proxied": proxied })
        }));
    }
    records
}

/// Returns a record as a line of text.
fn line(record: &Value) -> String {
    let field = |name| record[name].as_str().unwrap_or_default();
    format!("{} {} {}", field("name"), field("type"), field("content"))
}
