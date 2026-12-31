//! Runs the providers, which make the resources of vendors the declared ones.
//!
//! A provider is an app that runs in this process, on a log in memory. So the tokens are on no
//! host, and the machine of the log can be made before there is a log. The present resources are
//! read each time, and nothing about them is stored.

#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    fs,
    future::pending,
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use jiff::Timestamp;
use locket_core::{
    self as core, Address, AppName, Argument, Author, Batch, Command, Connected, Declared, Encoded,
    Encrypted, Event, Failed, HostName, Log, Output, Record, SecretKey, Signed, Switched,
    is_private,
};
use locket_log::{Local, Store, storage};
use locket_provider::Provided;
use locket_runtime::{App, Body, Outside, Runtime, World, begin};
use object_store::gcp::GoogleCloudStorageBuilder;
use serde_json::{Value, json};
use tokio::{
    select,
    time::{sleep, timeout},
};

use crate::{
    host::web::Internet,
    key,
    nix::{self, Configuration, Makes},
};

/// The time after which a vendor that does not answer has failed.
const PATIENCE: Duration = Duration::from_secs(300);

/// The same for one that has never answered.
const UNREACHABLE: Duration = Duration::from_secs(60);

/// A provider, and what it knows of the locket.
pub(crate) struct Provider<O> {
    pub(crate) makes: Makes,
    name: AppName,
    app: App<Local, Vendor<O>>,
    log: Local,
    known: locket_provider::Declared,
    has_answered: Arc<AtomicBool>,
    /// What it has printed.
    pub(crate) lines: Vec<String>,
    /// Why it has failed in [`start`](Self::start), and the number of lines that it had printed before.
    error: Option<(usize, anyhow::Error)>,
}

impl<O: Outside> Provider<O> {
    /// Loads a provider, whose token is in the file `<name>.secret`.
    pub(crate) async fn load(
        name: AppName,
        declared: nix::Provider,
        deletes: Vec<String>,
        token: &str,
        outside: Vendor<O>,
    ) -> Result<Self> {
        let key = SecretKey::generate();
        let account = |origin| {
            let token = [(this(), Encrypted::new(token.as_bytes(), &key))].into();
            anyhow::Ok(Argument::Account { origin, token })
        };
        let arguments = declared.accounts.into_iter().map(|(name, it)| Ok((name, account(it)?)));
        let arguments = arguments.collect::<Result<_>>()?;
        let component = fs::read(&declared.component)?;
        let has_answered = Arc::clone(&outside.has_answered);
        let loaded = load_app(&name, &component, arguments, key, outside);
        let (log, app) = Box::pin(loaded).await?;
        let resources = declared.resources.to_string();
        let known = locket_provider::Declared { resources, deletes, hosts: None, records: None };
        let (makes, lines) = (declared.makes, Vec::new());
        Ok(Self { makes, name, app, log, known, has_answered, lines, error: None })
    }

    /// Makes the resources the declared ones, as far as what is known permits, after `know` has
    /// added to it. Prints each change.
    pub(crate) async fn run(
        &mut self,
        know: impl FnOnce(&mut locket_provider::Declared),
    ) -> Result<()> {
        if let Some((printed, error)) = self.error.take() {
            self.lines[printed..].iter().for_each(|line| println!("{line}"));
            return Err(error);
        }
        know(&mut self.known);
        self.follow(true).await
    }

    /// Asks for what [`run`](Self::run) needs, as far as it follows from the configuration. Only for a
    /// provider that prints the changes and makes none.
    pub(crate) async fn start(&mut self) {
        let printed = self.lines.len();
        match self.follow(false).await {
            Ok(()) => self.lines.truncate(printed),
            Err(error) => self.error = Some((printed, error)),
        }
    }

    /// Follows the provider until it has ended or waits. If it does not print, it leaves an error that
    /// the provider returns to [`run`](Self::run), which has the same answers.
    async fn follow(&mut self, prints: bool) -> Result<()> {
        let Self { name, log, app, known, has_answered, lines, .. } = self;
        let mut batch = Batch::after(log.read(&[], None).await.position);
        batch.publish(&name, Some(known));
        let mut after = log.append(batch).await?;
        let follow = async {
            loop {
                let states = [Provided::key(&name), Failed::key(&name)];
                let page = timeout(PATIENCE, log.read(&states, Some(after))).await;
                let page = page.map_err(|_| anyhow!("the vendor does not answer"))?;
                after = page.position;
                for event in page.events {
                    if let Ok(Some(Failed { reason })) = event.decode() {
                        bail!(reason);
                    }
                    let Ok(Some(provided)) = event.decode::<Provided>() else { continue };
                    for line in provided.lines.into_iter().skip(lines.len()) {
                        if prints {
                            println!("{line}");
                        }
                        lines.push(line);
                    }
                    if let Some(reason) = provided.error.filter(|_| prints) {
                        bail!(reason);
                    } else if provided.has_ended {
                        return Ok(());
                    }
                }
            }
        };
        // r[provider.unreachable]
        let unreachable = async {
            sleep(UNREACHABLE).await;
            if has_answered.load(Relaxed) {
                pending::<()>().await;
            }
        };
        let result = select! {
            result = follow => result,
            () = unreachable => Err(anyhow!("the vendor does not answer")),
            () = app.run() => Err(anyhow!("it has ended")),
        };
        result.with_context(|| format!("the provider `{name}`"))
    }
}

/// Returns the name of this process as a host.
fn this() -> HostName {
    "locket".parse().expect("this is a valid name")
}

/// Loads an app in this process, on a log in memory.
///
/// `key` decrypts the tokens of its accounts.
async fn load_app<O: Outside>(
    name: &AppName,
    component: &[u8],
    arguments: BTreeMap<String, Argument>,
    key: SecretKey,
    outside: O,
) -> Result<(Local, App<Local, O>)> {
    let store = Store::open(storage("memory:///", None)?).await?;
    let log = store.log(Author::Host(this()));
    let world = World::of(component).map_err(|error| anyhow!("`{name}`: {error}"))?;
    let app =
        core::App { hosts: [this()].into(), component: log.store(component).await?, arguments };
    let mut batch = Batch::after(log.read(&[], None).await.position);
    let apps = [(name.clone(), app.clone())].into();
    begin(&log, &mut batch, &apps, &[(app.component, world)].into()).await;
    let declared = Encoded::new(&Declared { apps, ..Declared::default() });
    let next =
        core::Configuration { number: 1, hosts: BTreeMap::new(), declared, commit: String::new() };
    batch.publish("", Some(&Signed::new(&next, &key)));
    store.log(Author::Locket).append(batch).await?;
    let next = log.read(&[Signed::<core::Configuration>::key("")], None).await.events;
    let runtime = Runtime::new(this(), key, log.clone(), outside);
    let app = runtime.load(name.clone(), &app, &next[0]).await;
    Ok((log, app.map_err(|error| anyhow!("`{name}`: {error:#}"))?))
}

/// The network of a provider.
pub(crate) struct Vendor<O> {
    outside: O,
    /// Whether a request that changes something is printed and not sent.
    shows: bool,
    /// The credentials of the hosts by the texts that a request has in place of them.
    credentials: BTreeMap<String, String>,
    /// Whether a request has had an answer, also one that limits the rate.
    has_answered: Arc<AtomicBool>,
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
            Ok(it) if it.status().is_server_error() => it.status().to_string(),
            Err(error) => error.to_string(),
            Ok(it) => {
                self.has_answered.store(true, Relaxed);
                if !is_limited(it.status(), it.headers()) {
                    return response;
                }
                "it limits the rate".to_owned()
            }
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
    for (name, declared) in all {
        let file = format!("{name}.secret");
        let secret = String::from_utf8(key::unseal(Path::new(&file), &file, key)?)?;
        // Another provider does not make a machine, and could send a credential to its vendor.
        let makes_machines = declared.makes == Makes::Machines;
        let credentials = if makes_machines { credentials(of, key)? } else { BTreeMap::new() };
        let (outside, has_answered) = (Internet::new()?, Arc::default());
        let vendor = Vendor { outside, shows, credentials, has_answered };
        let token = token(secret).await?;
        providers.push(Provider::load(name, declared, deletes.to_vec(), &token, vendor).await?);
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

    let names = declared.routes.keys().filter_map(|address| address.split('/').next());
    let names = names.filter(|name| !is_private(name)).map(|name| (name, true));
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
