//! [`Inner`]: a kernel's state, and the one operation it performs: delivering a request from a
//! principal to a component's export, where the declaration allows it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use identity::paseto::{self, Claims};
use identity::{Credential, EndpointId, Format, Host, Locket, Seed};
use locket::declaration::{Declaration, Hosts, Source};
use locket::kernel::{self, Status};
use locket::{Client, Error, Hash, Interface, Placement, Principal, Request as _, Result, log};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::instance::{Backoff, Jobs, Slot};
use crate::wire::{self, HttpResponse, Sender};
use crate::{Builder, Clock, Directories, Handler, Proc, Wire, handler, web};

/// The key a kernel is constructed with: a host's credential, or an operator's locket seed.
#[derive(Debug)]
pub(crate) enum Keys {
    /// A host's kernel.
    Host(Credential<Host>),
    /// An operator's kernel.
    Operator(Seed<Locket>),
}

/// How long an operator's token for its endpoint is valid.
const TOKEN: Duration = Duration::from_secs(10 * 60);

/// A kernel's state.
pub(crate) struct Inner {
    me: Weak<Inner>,
    principal: Principal,
    /// The host's name, on a host's kernel.
    host: Option<String>,
    pub(crate) keys: Keys,
    /// The locket's id, which signs an operator's token.
    locket: [u8; 32],
    wire: Arc<dyn Wire>,
    pub(crate) proc: Arc<dyn Proc>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) seed: Option<u64>,
    pub(crate) directories: Directories,
    applied: watch::Sender<Option<Arc<Applied>>>,
    slots: Mutex<BTreeMap<String, Slot>>,
    /// The handlers in the kernel's own code, by component and package.
    natives: Mutex<BTreeMap<(String, String), Arc<dyn Handler>>>,
    /// The operator's endpoint that last sent a request.
    operator: Mutex<Option<EndpointId>>,
    watcher: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner")
            .field("principal", &self.principal)
            .field("directories", &self.directories)
            .finish_non_exhaustive()
    }
}

/// The declaration a kernel applies.
#[derive(Debug)]
pub(crate) struct Applied {
    pub(crate) declaration: Arc<Declaration>,
    /// Its offset in the log; `None` where an operator handed it.
    pub(crate) offset: Option<u64>,
    /// The operator that handed it, which serves its blobs.
    pub(crate) operator: Option<EndpointId>,
}

/// The declaration as the cache directory keeps it.
#[derive(Serialize, Deserialize)]
struct Cached {
    offset: Option<u64>,
    declaration: Declaration,
}

impl Format for Cached {
    const NAME: &'static str = "a cached declaration";
}

/// Where a request is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// On this kernel.
    Local,
    /// On the kernel of this endpoint.
    Peer(EndpointId),
}

impl Inner {
    /// Starts the kernel `builder` states: listens on its wire, applies the declaration its cache
    /// holds, and on a host reads the newest from the log.
    pub(crate) fn start(builder: Builder) -> Arc<Inner> {
        let (principal, host, locket) = match &builder.keys {
            Keys::Host(credential) => {
                let host = credential.names().host.to_string();
                (
                    Principal::Host(host.clone()),
                    Some(host),
                    *credential.locket().as_bytes(),
                )
            }
            Keys::Operator(locket) => (Principal::Operator, None, *locket.id().as_bytes()),
        };
        let inner = Arc::new_cyclic(|me| Inner {
            me: me.clone(),
            principal,
            host,
            keys: builder.keys,
            locket,
            wire: builder.wire,
            proc: builder.proc,
            clock: builder.clock,
            seed: builder.seed,
            directories: builder.directories,
            applied: watch::Sender::new(None),
            slots: Mutex::default(),
            natives: Mutex::default(),
            operator: Mutex::default(),
            watcher: Mutex::default(),
        });
        inner.wire.listen(wire::inbound(&inner));
        let native = handler::Kernel(Arc::downgrade(&inner));
        inner.register(kernel::NAME, kernel::Request::PACKAGE, Arc::new(native));
        let cached = std::fs::read(inner.directories.cache.join("declaration")).ok();
        let cached = cached.and_then(|bytes| Cached::decode(&bytes).ok());
        let after = cached.as_ref().and_then(|cached| cached.offset);
        if let Some(cached) = cached {
            let declaration = Arc::new(cached.declaration);
            inner.apply(Applied {
                declaration,
                offset: cached.offset,
                operator: None,
            });
        }
        if inner.host.is_some() {
            let watcher = tokio::spawn(read_declarations(Arc::downgrade(&inner), after));
            *lock(&inner.watcher) = Some(watcher);
        }
        inner
    }

    /// Stops every instance and the reading of the log.
    pub(crate) fn stop(&self) {
        if let Some(watcher) = lock(&self.watcher).take() {
            watcher.abort();
        }
        let slots = std::mem::take(&mut *lock(&self.slots));
        drop(slots);
        lock(&self.natives).clear();
    }

    pub(crate) fn principal(&self) -> &Principal {
        &self.principal
    }

    pub(crate) fn id(&self) -> EndpointId {
        self.wire.id()
    }

    /// Returns the declaration applied.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.applied
            .borrow()
            .as_ref()
            .map(|applied| applied.declaration.clone())
    }

    /// Returns the declaration applied, with its offset and operator.
    pub(crate) fn applied(&self) -> Option<Arc<Applied>> {
        self.applied.borrow().clone()
    }

    /// Returns the operator's endpoint that last sent a request.
    pub(crate) fn operator(&self) -> Option<EndpointId> {
        *lock(&self.operator)
    }

    /// Applies `declaration`, which `operator` handed, until the log holds a newer one.
    pub(crate) fn declare(&self, declaration: Declaration, operator: Option<EndpointId>) {
        let declaration = Arc::new(declaration);
        self.apply(Applied {
            declaration,
            offset: None,
            operator,
        });
    }

    /// Returns what the kernel runs.
    pub(crate) fn status(&self) -> Status {
        let applied = self.applied();
        let natives = lock(&self.natives);
        let slots = lock(&self.slots);
        let mut components = Vec::new();
        for (name, component) in applied
            .iter()
            .flat_map(|applied| &applied.declaration.components)
        {
            if !self.runs(&component.hosts) {
                continue;
            }
            let native = natives.keys().any(|(native, _)| native == name);
            components.push(match slots.get(name) {
                Some(slot) if !native => slot.status(name),
                _ => kernel::Component {
                    name: name.clone(),
                    hash: None,
                    state: kernel::State::Running,
                },
            });
        }
        Status {
            host: self
                .host
                .clone()
                .unwrap_or_else(|| self.principal.to_string()),
            version: identity::VERSION.to_owned(),
            declaration: applied.and_then(|applied| applied.offset),
            components,
        }
    }

    /// Handles `package` for `component` with `handler`, in place of the component's export.
    pub(crate) fn register(&self, component: &str, package: &str, handler: Arc<dyn Handler>) {
        let key = (component.to_owned(), package.to_owned());
        lock(&self.natives).insert(key, handler);
        lock(&self.slots).remove(component);
    }

    /// Returns whether a component placed on `hosts` runs on this kernel.
    fn runs(&self, hosts: &Hosts) -> bool {
        match (hosts, &self.host) {
            (Hosts::Named(hosts), Some(host)) => hosts.contains(host),
            (Hosts::Operator, None) => true,
            (Hosts::Named(_) | Hosts::Operator, _) => false,
        }
    }

    /// Applies `applied`: starts each component it places here that is not running as it
    /// states, stops each it no longer places, and writes it to the cache directory.
    fn apply(&self, applied: Applied) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let declaration = applied.declaration.clone();
        let cached = Cached {
            offset: applied.offset,
            declaration: (*declaration).clone(),
        };
        self.applied.send_replace(Some(Arc::new(applied)));
        let natives = lock(&self.natives);
        let native = |name: &str| natives.keys().any(|(component, _)| component == name);
        let placed: BTreeMap<_, _> = declaration
            .components
            .iter()
            .filter(|(name, component)| self.runs(&component.hosts) && !native(name))
            .collect();
        let mut slots = lock(&self.slots);
        slots.retain(|name, slot| {
            placed
                .get(name)
                .is_some_and(|component| **component == slot.component)
        });
        for (name, component) in &placed {
            if !slots.contains_key(name.as_str()) {
                let slot = Slot::start(&me, declaration.clone(), name, (*component).clone());
                slots.insert(name.to_string(), slot);
            }
        }
        let blobs = placed
            .values()
            .filter_map(|component| match &component.source {
                Source::Blob(blob) => Some(blob.hash),
                Source::Derivation(_) => None,
            });
        let hashes: Vec<Hash> = blobs.chain(slots.values().filter_map(Slot::hash)).collect();
        let cache = self.directories.cache.clone();
        tokio::task::spawn_blocking(move || {
            let written = identity::file::write(cache.join("declaration"), 0o600, |file| {
                std::io::Write::write_all(file, &cached.encode())
            });
            if let Err(error) = written {
                tracing::warn!("caching the declaration failed: {error}");
            }
            prune(&cache.join("components"), &hashes);
        });
    }

    /// Answers `request` from `peer`.
    pub(crate) async fn inbound(
        &self,
        peer: EndpointId,
        request: wire::Request,
    ) -> Result<Vec<u8>> {
        let principal = self.principal_of(peer, &request.sender);
        let wire::Request {
            target,
            package,
            interface,
            bytes,
            ..
        } = request;
        self.deliver(principal, &target, &package, interface, bytes)
            .await
    }

    /// Answers the `wasi:http` request `request` from `peer`, a host or an operator.
    pub(crate) async fn inbound_http(&self, peer: EndpointId, request: wire::Http) -> HttpResponse {
        match self.principal_of(peer, &request.sender) {
            Principal::Host(_) | Principal::Component(_) | Principal::Operator => {
                self.serve_http(&request.target, request.request).await
            }
            Principal::Person(_) | Principal::Anonymous => web::status(http::StatusCode::FORBIDDEN),
        }
    }

    /// Returns the principal of a request from `peer` that `sender` states.
    ///
    /// A host of the declaration is the host, or its component the sender names; an endpoint
    /// whose token the locket's key signed is the operator; any other is anonymous.
    fn principal_of(&self, peer: EndpointId, sender: &Sender) -> Principal {
        if let Some(declaration) = self.declaration() {
            let host = declaration
                .hosts
                .iter()
                .find(|(_, host)| host.id == *peer.as_bytes());
            if let Some((host, _)) = host {
                return match &sender.component {
                    Some(component) => Principal::Component(Placement {
                        component: component.clone(),
                        host: host.clone(),
                    }),
                    None => Principal::Host(host.clone()),
                };
            }
        }
        let now = self.clock.now().as_secs();
        let operator = sender.token.as_deref().is_some_and(|token| {
            paseto::verify(token, &self.locket, now)
                .is_ok_and(|claims| claims.subject == hex::encode(peer.as_bytes()))
        });
        if operator {
            *lock(&self.operator) = Some(peer);
            return Principal::Operator;
        }
        Principal::Anonymous
    }

    /// Returns the operator's token for its endpoint; `None` on a host.
    fn token(&self) -> Option<String> {
        let Keys::Operator(locket) = &self.keys else {
            return None;
        };
        let issued = self.clock.now().as_secs();
        let claims = Claims {
            subject: hex::encode(self.id().as_bytes()),
            issued,
            expires: issued + TOKEN.as_secs(),
        };
        Some(paseto::sign(&locket.endpoint_key(), &claims))
    }

    /// Delivers `bytes` from `principal` on the interface `interface` of `package` to `target`,
    /// where the declaration admits it: to the handler registered for it, or to the export of
    /// its instance.
    pub(crate) async fn deliver(
        &self,
        principal: Principal,
        target: &str,
        package: &str,
        interface: Interface,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let admitted = match self.declaration() {
            Some(declaration) => declaration.admits(&principal, target, package, interface),
            None => principal == Principal::Operator,
        };
        if !admitted {
            return Err(Error::Reject(format!(
                "{principal} may not send `{package}/{interface}` to `{target}`"
            )));
        }
        let served = match interface {
            Interface::Client => package,
            _ => log::Request::PACKAGE,
        };
        let native = lock(&self.natives)
            .get(&(target.to_owned(), served.to_owned()))
            .cloned();
        if let Some(native) = native {
            return native.handle(principal, bytes).await;
        }
        self.jobs(target)?
            .request(principal, served.to_owned(), bytes)
            .await
    }

    /// Returns the jobs of `target`'s instance on this kernel.
    fn jobs(&self, target: &str) -> Result<Jobs> {
        let slots = lock(&self.slots);
        let slot = slots.get(target);
        slot.map(Slot::jobs)
            .ok_or_else(|| Error::Retry(format!("`{target}` does not run here")))
    }

    /// Returns where a request for `component` is delivered: on `host`, or where the declaration
    /// routes it from this kernel.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the declaration names no such host or component, and
    /// [`Error::Retry`] where this kernel holds no declaration.
    pub(crate) fn place(&self, component: &str, host: Option<&str>) -> Result<Place> {
        let declaration = self.declaration();
        let host = match host {
            Some(host) => host,
            None if lock(&self.natives)
                .keys()
                .any(|(native, _)| native == component) =>
            {
                return Ok(Place::Local);
            }
            None => {
                let declaration = declaration.as_deref().ok_or_else(undeclared)?;
                let hosts = declaration
                    .components
                    .get(component)
                    .map(|component| &component.hosts);
                match hosts {
                    None => return Err(Error::Reject(format!("no component `{component}`"))),
                    Some(Hosts::Operator) if self.host.is_none() => return Ok(Place::Local),
                    Some(Hosts::Operator) => {
                        return Err(Error::Retry(format!("`{component}` runs on an operator")));
                    }
                    Some(Hosts::Named(_)) => {
                        let from = self.host.as_deref().unwrap_or_default();
                        let host = declaration.host(component, from);
                        let host = host
                            .ok_or_else(|| Error::Reject(format!("no host runs `{component}`")))?;
                        return self.place(component, Some(host));
                    }
                }
            }
        };
        if self.host.as_deref() == Some(host) {
            return Ok(Place::Local);
        }
        let declaration = declaration.ok_or_else(undeclared)?;
        let id = declaration.hosts.get(host).map(|host| host.id);
        let id = id.ok_or_else(|| Error::Reject(format!("no host `{host}`")))?;
        EndpointId::from_bytes(&id)
            .map(Place::Peer)
            .map_err(|error| Error::Reject(format!("invalid id of `{host}`: {error}")))
    }

    /// Sends `bytes` from `sender`, a component of this kernel's or the kernel itself, on the
    /// interface `interface` of `package` to `target`, at `place`.
    pub(crate) async fn send(
        &self,
        place: Place,
        sender: Option<&str>,
        target: &str,
        package: &str,
        interface: Interface,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        match place {
            Place::Local => {
                let principal = match (sender, &self.host) {
                    (Some(component), Some(host)) => Principal::Component(Placement {
                        component: component.to_owned(),
                        host: host.clone(),
                    }),
                    _ => self.principal.clone(),
                };
                self.deliver(principal, target, package, interface, bytes)
                    .await
            }
            Place::Peer(peer) => {
                let request = wire::Request {
                    sender: Sender {
                        component: sender.map(str::to_owned),
                        token: self.token(),
                    },
                    target: target.to_owned(),
                    package: package.to_owned(),
                    interface,
                    bytes,
                };
                self.wire.send(peer, request).await
            }
        }
    }

    /// Sends `bytes` from the component `component` on the import `interface` of `package`,
    /// where the declaration routes it.
    pub(crate) async fn send_from(
        &self,
        component: &str,
        package: &str,
        interface: Interface,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let target = declaration
            .route(component, package, interface)
            .ok_or_else(|| {
                Error::Reject(format!(
                    "no route for `{package}/{interface}` from `{component}`"
                ))
            })?;
        let place = self.place(target, None)?;
        self.send(place, Some(component), target, package, interface, bytes)
            .await
    }

    /// Sends `bytes` from the kernel itself on the interface `interface` of `package`, to the
    /// package's handler for `client` and to `log` for a topic's.
    pub(crate) async fn send_own(
        &self,
        package: &str,
        interface: Interface,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let target = handler_of(&declaration, package, interface)?;
        let place = self.place(target, None)?;
        self.send(place, None, target, package, interface, bytes)
            .await
    }

    /// Sends `bytes` from the kernel itself to the operator `peer`, on the interface `interface`
    /// of `package`, for its handler.
    async fn send_operator(
        &self,
        peer: EndpointId,
        package: &str,
        interface: Interface,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let target = handler_of(&declaration, package, interface)?;
        self.send(Place::Peer(peer), None, target, package, interface, bytes)
            .await
    }

    /// Answers the `wasi:http` request `request` from a component of this kernel's, routed by
    /// its authority to the component that serves the name: from the person its bearer token
    /// names, or from anyone.
    pub(crate) async fn route_http(
        &self,
        component: &str,
        mut request: wire::HttpRequest,
    ) -> std::result::Result<HttpResponse, wasmtime_wasi_http::Error> {
        let declaration = self
            .declaration()
            .ok_or(wasmtime_wasi_http::Error::DestinationNotFound)?;
        let name = request.uri().host().map(str::to_owned).or_else(|| {
            let host = request.headers().get(http::header::HOST)?.to_str().ok()?;
            Some(host.split(':').next().unwrap_or(host).to_owned())
        });
        let name = name.ok_or(wasmtime_wasi_http::Error::HttpRequestUriInvalid)?;
        let target = declaration
            .named(&name)
            .ok_or(wasmtime_wasi_http::Error::DestinationNotFound)?;
        let principal = match web::bearer(request.headers()) {
            None => Principal::Anonymous,
            Some(token) => {
                let now = self.clock.now().as_secs();
                let person = declaration
                    .issuers
                    .iter()
                    .find_map(|issuer| paseto::verify(token, issuer, now).ok());
                match person {
                    Some(claims) => Principal::Person(claims.subject),
                    None => return Ok(web::status(http::StatusCode::UNAUTHORIZED)),
                }
            }
        };
        if !declaration.opens(&principal, target) {
            return Ok(web::status(match principal {
                Principal::Anonymous => http::StatusCode::UNAUTHORIZED,
                _ => http::StatusCode::FORBIDDEN,
            }));
        }
        web::name(request.headers_mut(), &principal);
        let place = self.place(target, None).map_err(web::unreachable)?;
        Ok(match place {
            Place::Local => self.serve_http(target, request).await,
            Place::Peer(peer) => {
                let sender = Sender {
                    component: Some(component.to_owned()),
                    token: self.token(),
                };
                let http = wire::Http {
                    sender,
                    target: target.to_owned(),
                    request,
                };
                self.wire.http(peer, http).await.map_err(web::unreachable)?
            }
        })
    }

    /// Answers `request` in `target`'s instance on this kernel.
    async fn serve_http(&self, target: &str, request: wire::HttpRequest) -> HttpResponse {
        match self.jobs(target) {
            Ok(jobs) => jobs.http(request).await,
            Err(_) => web::status(http::StatusCode::SERVICE_UNAVAILABLE),
        }
    }
}

/// Returns the component that handles the interface `interface` of `package`: the package's
/// handler for `client`, and `log` for a topic's.
fn handler_of<'a>(
    declaration: &'a Declaration,
    package: &str,
    interface: Interface,
) -> Result<&'a str> {
    let served = match interface {
        Interface::Client => package,
        _ => log::Request::PACKAGE,
    };
    declaration
        .handler(served)
        .ok_or_else(|| Error::Reject(format!("no one component handles `{served}`")))
}

/// Returns the error of a request a kernel cannot route before it holds a declaration.
fn undeclared() -> Error {
    Error::Retry("no declaration".into())
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes each component file of `directory`, `<hash>.wasm`, but those of `hashes`.
fn prune(directory: &std::path::Path, hashes: &[Hash]) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(hash) = name.to_str().and_then(|name| name.strip_suffix(".wasm")) else {
            continue;
        };
        if !hashes.iter().any(|kept| kept.to_string() == hash) {
            drop(std::fs::remove_file(entry.path()));
        }
    }
}

/// The kernel as a [`Client`] of the components that serve it.
pub(crate) struct Own<'a>(pub(crate) &'a Inner);

impl Client for Own<'_> {
    async fn send_bytes(
        &self,
        package: &str,
        interface: Interface,
        request: Vec<u8>,
    ) -> Result<Vec<u8>> {
        self.0.send_own(package, interface, request).await
    }
}

/// The kernel as a [`Client`] of an operator's handlers.
pub(crate) struct Operator<'a>(pub(crate) &'a Inner, pub(crate) EndpointId);

impl Client for Operator<'_> {
    async fn send_bytes(
        &self,
        package: &str,
        interface: Interface,
        request: Vec<u8>,
    ) -> Result<Vec<u8>> {
        self.0
            .send_operator(self.1, package, interface, request)
            .await
    }
}

/// Applies the newest declaration of the log, as it is published, after the offset `after`.
async fn read_declarations(inner: Weak<Inner>, mut after: Option<u64>) {
    let mut backoff = Backoff::new();
    loop {
        let Some(kernel) = inner.upgrade() else {
            return;
        };
        let mut changed = kernel.applied.subscribe();
        let read = match after {
            None => match Own(&kernel).get::<Declaration>(&()).await {
                Ok(Some(record)) => Ok(vec![record]),
                Ok(None) => Own(&kernel).watch::<Declaration>(None, 16).await,
                Err(error) => Err(error),
            },
            Some(_) => Own(&kernel).watch::<Declaration>(after, 16).await,
        };
        match read {
            Ok(mut records) => {
                backoff.reset();
                if let Some(record) = records.pop() {
                    after = Some(record.offset);
                    if let Some(declaration) = record.value {
                        let declaration = Arc::new(declaration);
                        kernel.apply(Applied {
                            declaration,
                            offset: after,
                            operator: None,
                        });
                    }
                }
            }
            Err(error) => {
                tracing::debug!("reading the declaration failed: {error}");
                drop(kernel);
                tokio::select! {
                    () = tokio::time::sleep(backoff.next()) => {}
                    _ = changed.changed() => {}
                }
            }
        }
    }
}
