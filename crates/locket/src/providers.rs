//! Runs the providers, which make the resources of vendors the declared ones.
//!
//! A provider is an app that runs in this process, on a log in memory. So the tokens are on no
//! host, and the machine of the log can be made before there is a log. The present resources are
//! read each time, and nothing about them is stored.

#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, fs, io, path::Path, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use jiff::Timestamp;
use locket_core::{
    self as core, Address, Answer, AppName, Argument, Author, Batch, Command, Connected, Declared,
    Encoded, Encrypted, Event, Failed, HostName, Log, Output, Record, SecretKey, Signed, Switched,
    Target,
};
use locket_log::{Local, Store, storage};
use locket_provider::Provided;
use locket_runtime::{App, Body, Outside, Runtime, World, begin};
use object_store::gcp::GoogleCloudStorageBuilder;
use serde_json::{Value, json};
use tokio::{select, time::timeout};

use crate::{
    host::web::Internet,
    key,
    nix::{self, Configuration, Makes},
};

/// The time after which a vendor that does not answer has failed.
const PATIENCE: Duration = Duration::from_secs(300);

/// The same for one that has never answered.
const UNREACHABLE: Duration = Duration::from_secs(90);

/// A provider of the configuration.
pub(crate) struct Provider<O> {
    name: AppName,
    pub(crate) described: nix::Provider,
    token: String,
    /// The ids of the resources that it may delete.
    deletes: Vec<String>,
    vendor: Vendor<O>,
}

impl<O: Outside + Clone> Provider<O> {
    // r[provider.first]
    /// Prints what has to change for the resources to be the declared ones, and then changes it,
    /// unless the command only prints it. Returns the lines.
    ///
    /// `hosts` are those that have ever been connected, if the log answers.
    pub(crate) async fn run(
        &self,
        hosts: Option<&[String]>,
        records: Option<&str>,
    ) -> Result<Vec<String>> {
        let (lines, shown) = self.follow(true, hosts, records).await;
        for line in &lines {
            println!("{line}");
        }
        shown?;
        if !self.vendor.shows {
            self.follow(false, hosts, records).await.1?;
        }
        Ok(lines)
    }

    /// Follows the provider until it has ended or waits. Returns its lines and its result.
    async fn follow(
        &self,
        shows: bool,
        hosts: Option<&[String]>,
        records: Option<&str>,
    ) -> (Vec<String>, Result<()>) {
        let (name, mut lines) = (&self.name, Vec::new());
        let result = async {
            let (log, app) = Box::pin(self.load(shows)).await?;
            let declared = locket_provider::Declared {
                resources: self.described.resources.to_string(),
                deletes: self.deletes.clone(),
                hosts: hosts.map(<[_]>::to_vec),
                records: records.map(str::to_owned),
            };
            let mut batch = Batch::after(log.read(&[], None).await.position);
            batch.publish(name, Some(&declared));
            let mut after = log.append(batch).await?;
            let follow = async {
                loop {
                    let states = [Provided::key(name), Failed::key(name)];
                    // r[provider.unreachable]
                    let answers = log.read(&[Answer::key(name)], None).await.events;
                    let limit = if answers.is_empty() { UNREACHABLE } else { PATIENCE };
                    let page = timeout(limit, log.read(&states, Some(after))).await;
                    let page = page.map_err(|_| anyhow!("the vendor does not answer"))?;
                    after = page.position;
                    for event in page.events {
                        if let Ok(Some(Failed { reason })) = event.decode() {
                            bail!(reason);
                        }
                        let Ok(Some(provided)) = event.decode::<Provided>() else { continue };
                        lines = provided.lines;
                        if let Some(reason) = provided.error {
                            bail!(reason);
                        } else if provided.has_ended {
                            return Ok(());
                        }
                    }
                }
            };
            select! {
                result = follow => result,
                () = app.run() => Err(anyhow!("it has ended")),
            }
        };
        let result = result.await.with_context(|| format!("the provider `{name}`"));
        (lines, result)
    }

    /// Loads the component as an app of this process, on a log in memory.
    async fn load(&self, shows: bool) -> Result<(Local, App<Local, Vendor<O>>)> {
        let Self { name, described: nix::Provider { component, accounts, .. }, token, .. } = self;
        let (key, this) = (SecretKey::generate(), "locket".parse::<HostName>()?);
        let account = |origin: &String| {
            let token = [(this.clone(), Encrypted::new(token.as_bytes(), &key))].into();
            Argument::Account { origin: origin.clone(), token }
        };
        let arguments = accounts.iter().map(|(name, it)| (name.clone(), account(it))).collect();
        let store = Store::open(storage("memory:///", None)?).await?;
        let log = store.log(Author::Host(this.clone()));
        let component = fs::read(component)?;
        let world = World::of(&component).map_err(|error| anyhow!("{error}"))?;
        let component = log.store(&component[..]).await?;
        let app = core::App { hosts: [this.clone()].into(), component, arguments };
        let mut batch = Batch::after(log.read(&[], None).await.position);
        let apps = [(name.clone(), app.clone())].into();
        begin(&log, &mut batch, &apps, &[(component, world)].into()).await;
        let declared = Encoded::new(&Declared { apps, ..Declared::default() });
        let (hosts, commit) = (BTreeMap::new(), String::new());
        let next = core::Configuration { number: 1, hosts, declared, commit };
        batch.publish("", Some(&Signed::new(&next, &key)));
        store.log(Author::Locket).append(batch).await?;
        let next = log.read(&[Signed::<core::Configuration>::key("")], None).await.events;
        let vendor = Vendor { shows, ..self.vendor.clone() };
        let runtime = Runtime::new(this, key, log.clone(), vendor);
        let app = runtime.load(name.clone(), &app, &next[0]).await;
        Ok((log, app.map_err(|error| anyhow!("{error:#}"))?))
    }
}

/// The network of a provider.
#[derive(Clone)]
pub(crate) struct Vendor<O> {
    outside: O,
    /// Whether a request that changes something is answered here and not sent.
    shows: bool,
    /// The credentials of the hosts by the texts that a request has in place of them.
    credentials: BTreeMap<String, String>,
}

impl<O: Outside> Outside for Vendor<O> {
    async fn send(&self, request: Request<Body>) -> io::Result<Response<Body>> {
        let (mut head, body) = request.into_parts();
        let mut body = String::from_utf8_lossy(&body.collect().await?.to_bytes()).into_owned();
        let full = |body| Body::new(Full::new(Bytes::from(body)).map_err(|never| match never {}));
        // r[provider.diff]
        if self.shows && head.method != Method::GET {
            return Ok(Response::new(full(body)));
        }
        // r[provider.secret]
        let has_credential = self.credentials.keys().any(|name| body.contains(name));
        for (name, credential) in &self.credentials {
            body = body.replace(name, credential);
        }
        head.headers.insert(header::CONTENT_LENGTH, body.len().into());
        let host = head.uri.host().unwrap_or_default().to_owned();
        let response = self.outside.send(Request::from_parts(head, full(body))).await;
        // An error can quote the request.
        let response = response.map(|it| {
            let is_hidden = has_credential && !it.status().is_success();
            let hidden = || full("it is not shown, since the request had a credential".to_owned());
            if is_hidden { it.map(|_| hidden()) } else { it }
        });
        let problem = match &response {
            Ok(it) if is_limited(it.status(), it.headers()) => "it limits the rate".to_owned(),
            Ok(it) if it.status().is_server_error() => it.status().to_string(),
            Ok(_) => return response,
            Err(error) => error.to_string(),
        };
        eprintln!("asking `{host}` again: {problem}");
        Err(io::Error::other(problem))
    }

    fn run(&self, command: Command) -> impl Future<Output = Output> + Send {
        self.outside.run(command)
    }

    fn now(&self) -> Timestamp {
        self.outside.now()
    }

    fn seed(&self) -> [u8; 32] {
        self.outside.seed()
    }
}

/// Returns whether a vendor asks for a later repetition. GitHub does so with the
/// [status 403](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api).
fn is_limited(status: StatusCode, headers: &HeaderMap) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::FORBIDDEN && headers.contains_key(header::RETRY_AFTER)
}

/// Loads the providers of the configuration, which only print the changes if `shows` is set.
pub(crate) async fn load(
    all: BTreeMap<AppName, nix::Provider>,
    of: &Configuration,
    key: &SecretKey,
    shows: bool,
    deletes: &[String],
) -> Result<Vec<Provider<Internet>>> {
    let mut providers = Vec::new();
    for (name, described) in all {
        let file = format!("accounts/{name}/token.secret");
        let secret = String::from_utf8(key::unseal(Path::new(&file), &file, key)?)?;
        // Another provider does not make a machine, and could send a credential to its vendor.
        let makes_machines = described.makes == Makes::Machines;
        let credentials = if makes_machines { credentials(of, key)? } else { BTreeMap::new() };
        let vendor = Vendor { outside: Internet::new()?, shows, credentials };
        let (token, deletes) = (token(secret).await?, deletes.to_vec());
        providers.push(Provider { name, described, token, deletes, vendor });
    }
    Ok(providers)
}

/// Returns the token that a secret is, or one for an hour if it is the key of a service account of
/// Google Cloud.
async fn token(secret: String) -> Result<String> {
    if !secret.starts_with('{') {
        return Ok(secret.trim().to_owned());
    }
    let of = GoogleCloudStorageBuilder::new().with_bucket_name("any");
    let of = of.with_service_account_key(secret).build()?;
    Ok(of.credentials().get_credential().await?.bearer.clone())
}

/// Returns the credential of each host as a JSON text, by the JSON text in place of it.
fn credentials(of: &Configuration, key: &SecretKey) -> Result<BTreeMap<String, String>> {
    let credential = |host: &HostName| {
        let credential = json!(key::credential(host.clone(), of, key)?);
        Ok((json!(format!("locket:credential/{host}")).to_string(), credential.to_string()))
    };
    of.hosts.keys().map(credential).collect()
}

/// Returns the hosts that have ever been connected.
pub(crate) async fn hosts(log: &impl Log) -> Vec<String> {
    let page = log.read(&[Connected::key(""), Switched::key("")], None).await;
    page.events.iter().map(|event| event.key.id()).collect()
}

/// Returns the records of the public addresses, which are `proxied`, and those of `modules`, and the
/// public hosts whose IPv4 addresses are not known.
///
/// A record of a module without a type has the addresses of the public hosts, and is not proxied.
pub(crate) async fn records(
    log: &impl Log,
    declared: &Declared,
    modules: &[Value],
) -> (Vec<Value>, Vec<HostName>) {
    let keys = declared.public.iter().map(|host| Address::key(host.to_string()));
    let events = log.read(&keys.collect::<Vec<_>>(), None).await.events;
    let address = |event: &Event| Some((event.key.id(), event.decode::<Address>().ok()??));
    let hosts = events.iter().filter_map(address).filter(|(_, it)| it.ipv4.is_some());
    let hosts: BTreeMap<_, _> = hosts.collect();
    let mut unknown: Vec<_> = declared.public.iter().cloned().collect();
    unknown.retain(|host| !hosts.contains_key(&host.to_string()));

    // Cloudflare ends TLS, which a service with its own certificate does itself.
    let is_proxied = |target: &Target| !matches!(target, Target::Tls(_));
    let names = declared.domains().map(|(name, target)| (name, is_proxied(target)));
    let (mut records, others): (Vec<_>, Vec<_>) =
        modules.iter().cloned().partition(|record| record["type"].is_string());
    let others = others.iter().filter_map(|record| Some((record["name"].as_str()?, false)));
    for (name, proxied) in names.chain(others).collect::<BTreeMap<_, _>>() {
        let addresses = hosts.values().flat_map(|it| [("A", &it.ipv4), ("AAAA", &it.ipv6)]);
        records.extend(addresses.filter(|(_, address)| address.is_some()).map(|(ty, address)| {
            json!({ "name": name, "type": ty, "content": address, "proxied": proxied })
        }));
    }
    (records, unknown)
}

/// Returns a record as a line of text.
pub(crate) fn line(record: &Value) -> String {
    let field = |name| record[name].as_str().unwrap_or_default();
    format!("{} {} {}", field("name"), field("type"), field("content"))
}
