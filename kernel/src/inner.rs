//! [`Inner`]: a kernel's state, and the one operation it performs: delivering a request from a
//! principal to a component's export, where the declaration admits it.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use identity::paseto;
use identity::{Credential, EndpointId, Host, Signature};
use locket::declaration::{Declaration, Signed, Source};
use locket::kernel::{self, Diagnostic, State, Status};
use locket::{Client, Error, Import, Interface, Placement, Principal, Request as _, Result, log, native};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use crate::instance::{Backoff, Jobs, Slot};
use crate::protocol::{self, Served};
use crate::store::{self, Protect, Store};
use crate::wire::{self, HttpResponse, Stream};
use crate::{Builder, Clock, Directories, Handler, Proc, Wire, handler, web};

/// How often the kernel publishes its status while nothing changes.
const STATUS: Duration = Duration::from_secs(60);

/// The most lines of standard error published at once.
const LINES: usize = 64;

/// The bytes a stream between two components of this kernel holds in flight each way.
const PIPE: usize = 64 << 10;

/// A kernel's state.
pub(crate) struct Inner {
    me: Weak<Inner>,
    pub(crate) credential: Credential<Host>,
    /// The host's name.
    pub(crate) host: String,
    wire: Arc<dyn Wire>,
    pub(crate) store: Store,
    pub(crate) proc: Arc<dyn Proc>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) seed: Option<u64>,
    /// Whether each line of a component's standard error, and each end of an instance, is also
    /// written to this process's standard error.
    pub(crate) stderr: bool,
    pub(crate) directories: Directories,
    /// The declaration applied.
    applied: watch::Sender<Option<Arc<Declaration>>>,
    /// Held while a declaration is compared with the one applied, kept and applied.
    declaring: Mutex<()>,
    slots: Mutex<BTreeMap<String, Slot>>,
    /// The handlers in the kernel's own code, by component and package.
    natives: Mutex<BTreeMap<(String, String), Arc<dyn Handler>>>,
    /// The protocols of native components, by ALPN.
    protocols: BTreeMap<Vec<u8>, Served>,
    /// Notified at each change of what the kernel runs.
    pub(crate) changed: Arc<Notify>,
    /// The lines its components write to standard error.
    pub(crate) diagnostics: mpsc::UnboundedSender<Diagnostic>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner")
            .field("host", &self.host)
            .field("directories", &self.directories)
            .finish_non_exhaustive()
    }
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
    /// Starts the kernel `builder` states: opens its store, listens on its wire, applies the
    /// declaration it keeps, and reads the newest from the log.
    ///
    /// # Errors
    ///
    /// Returns the error of a store or a release that does not open.
    pub(crate) async fn start(builder: Builder) -> io::Result<Arc<Inner>> {
        let Builder {
            credential,
            wire,
            directories,
            proc,
            clock,
            seed,
            release,
            memory,
            stderr,
            protocols,
        } = builder;
        let own = directories.state.join(native::KERNEL);
        std::fs::create_dir_all(&own)?;
        let (questions, asked) = mpsc::channel(1);
        let store = if memory {
            Store::memory(wire.clone(), clock.clone(), questions)
        } else {
            Store::open(&own.join("blobs"), wire.clone(), clock.clone(), questions).await?
        };
        if let Some(release) = &release {
            store.release(release).await?;
        }
        let (diagnostics, lines) = mpsc::unbounded_channel();
        let host = credential.names().host.to_string();
        let inner = Arc::new_cyclic(|me| Inner {
            me: me.clone(),
            credential,
            host,
            wire,
            store,
            proc,
            clock,
            seed,
            stderr,
            directories,
            applied: watch::Sender::new(None),
            declaring: Mutex::default(),
            slots: Mutex::default(),
            natives: Mutex::default(),
            protocols,
            changed: Arc::default(),
            diagnostics,
            tasks: Mutex::default(),
        });
        let alpns = inner.protocols.keys().cloned();
        let alpns = alpns.chain([store::ALPN.to_vec()]).collect();
        inner.wire.listen(wire::inbound(&inner), alpns);
        let declare = handler::Kernel(Arc::downgrade(&inner));
        inner.register(native::KERNEL, kernel::Declare::PACKAGE, Arc::new(declare));
        if let Ok(bytes) = std::fs::read(inner.kept())
            && let Ok(signed) = locket::decode::<Signed>(&bytes)
            && let Err(error) = inner.declare(signed)
        {
            tracing::warn!("the declaration kept does not apply: {error}");
        }
        let me = Arc::downgrade(&inner);
        *lock(&inner.tasks) = vec![
            tokio::spawn(read_declarations(me.clone())),
            tokio::spawn(publish_status(me.clone())),
            tokio::spawn(publish_diagnostics(me.clone(), lines)),
            tokio::spawn(protect(me, asked)),
        ];
        Ok(inner)
    }

    /// Stops every instance and every task of the kernel, and closes its store.
    pub(crate) fn stop(&self) {
        for task in std::mem::take(&mut *lock(&self.tasks)) {
            task.abort();
        }
        drop(std::mem::take(&mut *lock(&self.slots)));
        lock(&self.natives).clear();
        let store = self.store.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { store.shutdown().await });
        }
    }

    /// Writes `line` of the component `component` to this process's standard error as
    /// `<host>/<component>: <line>`, where the kernel is built to.
    pub(crate) fn echo(&self, component: &str, line: &str) {
        if self.stderr {
            eprintln!("{}/{component}: {line}", self.host);
        }
    }

    pub(crate) fn id(&self) -> EndpointId {
        self.wire.id()
    }

    /// Returns the file the kernel keeps its declaration in.
    fn kept(&self) -> PathBuf {
        self.directories
            .state
            .join(native::KERNEL)
            .join("declaration")
    }

    /// Returns the declaration applied.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.applied.borrow().clone()
    }

    /// Applies `signed` where the locket's key signed it and its serial is above the one
    /// applied, and keeps it on disk.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the signature is not the locket key's, the bytes are no
    /// declaration, or its serial is below the one applied.
    pub(crate) fn declare(&self, signed: Signed) -> Result<()> {
        let signature = <[u8; 64]>::try_from(signed.signature.as_slice())
            .map_err(|_| Error::Reject("a signature is 64 bytes".into()))?;
        let signature = Signature::from_bytes(&signature);
        self.credential
            .locket()
            .verify(&signed.declaration, &signature)
            .map_err(|_| Error::Reject("the locket's key did not sign the declaration".into()))?;
        let declaration: Declaration = locket::decode(&signed.declaration)?;
        let _declaring = lock(&self.declaring);
        if let Some(held) = self.declaration() {
            if *held == declaration {
                return Ok(());
            }
            if declaration.serial <= held.serial {
                return Err(Error::Reject(
                    "the declaration's serial is not above the one held".into(),
                ));
            }
        }
        let bytes = locket::encode(&signed);
        let written = identity::file::write(self.kept(), 0o600, |file| {
            io::Write::write_all(file, &bytes)
        });
        if let Err(error) = written {
            tracing::warn!("keeping the declaration failed: {error}");
        }
        self.applied.send_replace(Some(Arc::new(declaration)));
        self.run();
        Ok(())
    }

    /// Returns what the kernel runs.
    pub(crate) fn status(&self) -> Status {
        let declaration = self.declaration();
        let slots = lock(&self.slots);
        let placed = declaration
            .iter()
            .flat_map(|declaration| &declaration.components)
            .filter(|(_, component)| component.hosts.contains(&self.host));
        let components = placed
            .map(|(name, component)| {
                let state = match (&component.source, slots.get(name)) {
                    (Source::Native, _) => State::Running,
                    (Source::Blob(_), Some(slot)) => slot.state(),
                    (Source::Blob(_), None) => State::Waiting("not started".into()),
                };
                (name.clone(), state)
            })
            .collect();
        Status {
            host: self.host.clone(),
            version: identity::VERSION.to_owned(),
            serial: declaration.map(|declaration| declaration.serial),
            components,
        }
    }

    /// Handles `package` for the native component `component` with `handler`.
    pub(crate) fn register(&self, component: &str, package: &str, handler: Arc<dyn Handler>) {
        let key = (component.to_owned(), package.to_owned());
        lock(&self.natives).insert(key, handler);
    }

    /// Runs what the declaration applied places on this host: starts each component of
    /// WebAssembly that is not running as it states, and stops each it no longer places.
    fn run(&self) {
        let (Some(me), Some(declaration)) = (self.me.upgrade(), self.declaration()) else {
            return;
        };
        let placed: BTreeMap<_, _> = declaration
            .components
            .iter()
            .filter(|(_, component)| component.hosts.contains(&self.host))
            .filter(|(_, component)| matches!(component.source, Source::Blob(_)))
            .collect();
        let mut slots = lock(&self.slots);
        slots.retain(|name, slot| {
            placed
                .get(name)
                .is_some_and(|component| **component == slot.component)
        });
        for (name, component) in placed {
            if !slots.contains_key(name) {
                let slot = Slot::start(&me, declaration.clone(), name, component.clone());
                slots.insert(name.clone(), slot);
            }
        }
        self.changed.notify_one();
    }

    /// Returns the name of the host whose kernel `peer` is, where the declaration lists it.
    fn host_of(&self, declaration: &Declaration, peer: EndpointId) -> Option<String> {
        declaration
            .hosts
            .iter()
            .find(|(_, host)| host.id == *peer.as_bytes())
            .map(|(name, _)| name.clone())
    }

    /// Returns the principal of `component` on the kernel `peer`: the component on the host the
    /// declaration lists with `peer`'s key, or anonymous.
    fn principal_of(&self, peer: EndpointId, component: &str) -> Principal {
        let host = self
            .declaration()
            .and_then(|declaration| self.host_of(&declaration, peer));
        match host {
            Some(host) => Principal::Component(Placement {
                component: component.to_owned(),
                host,
            }),
            None => Principal::Anonymous,
        }
    }

    /// Answers `request` from `peer`.
    pub(crate) async fn inbound(&self, peer: EndpointId, request: wire::Request) -> Result<Vec<u8>> {
        let principal = self.principal_of(peer, &request.sender);
        self.deliver(principal, &request.target, request.import, request.bytes)
            .await
    }

    /// Answers the `wasi:http` request `request` from `peer`, a host of the locket's edge.
    pub(crate) async fn inbound_http(&self, peer: EndpointId, request: wire::Http) -> HttpResponse {
        let edge = self.declaration().is_some_and(|declaration| {
            self.host_of(&declaration, peer)
                .is_some_and(|host| declaration.edge().contains(&host.as_str()))
        });
        if !edge {
            return web::status(http::StatusCode::FORBIDDEN);
        }
        self.serve_http(&request.target, request.request).await
    }

    /// Serves `stream`, which `peer` opened on the protocol `alpn`: the blob store's to the
    /// declaration's hosts, and a native protocol's where the declaration admits its opening.
    pub(crate) async fn inbound_stream(&self, peer: EndpointId, alpn: &[u8], mut stream: Stream) {
        let Some(declaration) = self.declaration() else {
            return;
        };
        if alpn == store::ALPN {
            if self.host_of(&declaration, peer).is_some() {
                self.store.serve(stream).await;
            }
            return;
        }
        let Some(served) = self.protocols.get(alpn).cloned() else {
            return;
        };
        let component = match protocol::opening(&mut stream).await {
            Ok(component) => component,
            Err(error) => {
                tracing::debug!("an opening failed: {error}");
                return;
            }
        };
        let principal = self.principal_of(peer, &component);
        let import = Import {
            package: served.package.clone(),
            interface: Interface::Client,
        };
        let verdict = if declaration.admits(&principal, &served.component, &import) {
            Ok(())
        } else {
            Err(refused(&principal, &served.component, &import))
        };
        let admitted = verdict.is_ok();
        if protocol::answer(&mut stream, &verdict).await.is_ok() && admitted {
            served.protocol.serve(principal, stream).await;
        }
    }

    /// Delivers `bytes` from `principal` on `import` to `target`, where the declaration admits
    /// it: to the handler registered for it, or to the export of its instance.
    ///
    /// A declaration for the kernel is delivered from any principal: its signature is its
    /// authority.
    pub(crate) async fn deliver(
        &self,
        principal: Principal,
        target: &str,
        import: Import,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let declaring = target == native::KERNEL
            && import.package == kernel::Declare::PACKAGE
            && import.interface == Interface::Client;
        let admitted = declaring
            || self
                .declaration()
                .is_some_and(|declaration| declaration.admits(&principal, target, &import));
        if !admitted {
            return Err(refused(&principal, target, &import));
        }
        let export = export(&import).to_owned();
        let native = lock(&self.natives)
            .get(&(target.to_owned(), export.clone()))
            .cloned();
        if let Some(native) = native {
            return native.handle(principal, import, bytes).await;
        }
        self.jobs(target)?.request(principal, import, bytes).await
    }

    /// Returns the jobs of `target`'s instance on this kernel.
    fn jobs(&self, target: &str) -> Result<Jobs> {
        let slots = lock(&self.slots);
        let slot = slots.get(target);
        slot.map(Slot::jobs)
            .ok_or_else(|| Error::Retry(format!("`{target}` does not run here")))
    }

    /// Returns where a request for `component` is delivered: on `host`, or where the declaration
    /// runs it, this host first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the declaration names no such host or component, and
    /// [`Error::Retry`] where this kernel holds no declaration.
    pub(crate) fn place(&self, component: &str, host: Option<&str>) -> Result<Place> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let host = match host {
            Some(host) => host,
            None => declaration
                .host(component, &self.host)
                .ok_or_else(|| Error::Reject(format!("no host runs `{component}`")))?,
        };
        if host == self.host {
            return Ok(Place::Local);
        }
        let id = declaration.hosts.get(host).map(|host| host.id);
        let id = id.ok_or_else(|| Error::Reject(format!("no host `{host}`")))?;
        EndpointId::from_bytes(&id)
            .map(Place::Peer)
            .map_err(|error| Error::Reject(format!("invalid id of `{host}`: {error}")))
    }

    /// Sends `bytes` from `sender`, a component of this host, on `import` to `target`, at
    /// `place`.
    pub(crate) async fn send(
        &self,
        place: Place,
        sender: &str,
        target: &str,
        import: Import,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        match place {
            Place::Local => {
                let principal = Principal::Component(Placement {
                    component: sender.to_owned(),
                    host: self.host.clone(),
                });
                self.deliver(principal, target, import, bytes).await
            }
            Place::Peer(peer) => {
                let request = wire::Request {
                    sender: sender.to_owned(),
                    target: target.to_owned(),
                    import,
                    bytes,
                };
                self.wire.send(peer, request).await
            }
        }
    }

    /// Sends `bytes` from the component `component` of this host on the import `interface` of
    /// `package`, where the declaration routes it.
    pub(crate) async fn send_from(
        &self,
        component: &str,
        package: &str,
        interface: Interface,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let import = Import {
            package: package.to_owned(),
            interface,
        };
        let target = declaration.route(component, &import).ok_or_else(|| {
            Error::Reject(format!(
                "no route for `{package}/{interface}` from `{component}`"
            ))
        })?;
        let place = self.place(target, None)?;
        self.send(place, component, target, import, bytes).await
    }

    /// Opens a stream from the component `component` of this host on the protocol `alpn` of
    /// the native component that serves it on `host`, and returns it once admitted.
    pub(crate) async fn open(&self, component: &str, host: &str, alpn: &[u8]) -> Result<Stream> {
        let mut stream = match self.place(native::KERNEL, Some(host))? {
            Place::Local => {
                let (stream, served) = Stream::pair(PIPE);
                let (me, alpn) = (self.me.clone(), alpn.to_vec());
                let id = self.id();
                tokio::spawn(async move {
                    if let Some(me) = me.upgrade() {
                        me.inbound_stream(id, &alpn, served).await;
                    }
                });
                stream
            }
            Place::Peer(peer) => self.wire.open(peer, alpn).await?,
        };
        protocol::open(&mut stream, component).await?;
        Ok(stream)
    }

    /// Answers the `wasi:http` request `request` from the component `component` of this host,
    /// routed by its authority to the component that serves the name: from the person its
    /// bearer token names, or from anyone.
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
                let keys = declaration.issuer.iter().flat_map(|issuer| &issuer.keys);
                let person = keys
                    .into_iter()
                    .find_map(|key| paseto::verify(token, key, now).ok());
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
                let http = wire::Http {
                    sender: component.to_owned(),
                    target: target.to_owned(),
                    request,
                };
                self.wire.http(peer, http).await.map_err(web::unreachable)?
            }
        })
    }

    /// Answers `request` in `target`'s instance on this kernel.
    pub(crate) async fn serve_http(&self, target: &str, request: wire::HttpRequest) -> HttpResponse {
        match self.jobs(target) {
            Ok(jobs) => jobs.http(request).await,
            Err(_) => web::status(http::StatusCode::SERVICE_UNAVAILABLE),
        }
    }

    /// Returns the ids of the store hosts but this one's, the first leading.
    pub(crate) fn stores(&self) -> Vec<EndpointId> {
        let Some(declaration) = self.declaration() else {
            return Vec::new();
        };
        declaration
            .stores()
            .into_iter()
            .filter_map(|host| declaration.hosts.get(host))
            .filter_map(|host| EndpointId::from_bytes(&host.id).ok())
            .collect()
    }

    /// Returns the id of the host `host`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the declaration lists no such host.
    pub(crate) fn id_of(&self, host: &str) -> Result<EndpointId> {
        match self.place(native::KERNEL, Some(host))? {
            Place::Local => Ok(self.id()),
            Place::Peer(peer) => Ok(peer),
        }
    }
}

/// Returns the package whose export handles a request on `import`: the package's own for a
/// `client`, and `locket:log@1`'s, which `log` exports, for a topic's three.
pub(crate) fn export(import: &Import) -> &str {
    match import.interface {
        Interface::Client | Interface::Handler => &import.package,
        Interface::Producer | Interface::Reader | Interface::Consumer => log::Named::PACKAGE,
    }
}

/// Returns the refusal of a request on `import` from `principal` to `target`.
fn refused(principal: &Principal, target: &str, import: &Import) -> Error {
    Error::Reject(format!(
        "{principal} may not send `{}/{}` to `{target}`",
        import.package, import.interface
    ))
}

/// Returns the error of a request a kernel cannot route before it holds a declaration.
fn undeclared() -> Error {
    Error::Retry("no declaration".into())
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A native component of a kernel, as a [`Client`] of its imports.
pub(crate) struct As<'a>(pub(crate) &'a Inner, pub(crate) &'a str);

impl Client for As<'_> {
    async fn send_bytes(
        &self,
        package: &str,
        interface: Interface,
        request: Vec<u8>,
    ) -> Result<Vec<u8>> {
        self.0.send_from(self.1, package, interface, request).await
    }
}

/// Applies the newest declaration of the log, as it is published, read as the component
/// `kernel`.
async fn read_declarations(inner: Weak<Inner>) {
    let mut backoff = Backoff::new();
    let mut after = None;
    loop {
        let Some(kernel) = inner.upgrade() else {
            return;
        };
        let mut changed = kernel.applied.subscribe();
        let reader = As(&kernel, native::KERNEL);
        let read = match after {
            None => match reader.get::<Signed>(&()).await {
                Ok(Some(record)) => Ok(vec![record]),
                Ok(None) => reader.watch::<Signed>(None, 16).await,
                Err(error) => Err(error),
            },
            Some(_) => reader.watch::<Signed>(after, 16).await,
        };
        match read {
            Ok(records) => {
                backoff.reset();
                if let Some(record) = records.into_iter().next_back() {
                    after = Some(record.offset);
                    if let Some(signed) = record.value
                        && let Err(error) = kernel.declare(signed)
                    {
                        tracing::warn!("the declaration published does not apply: {error}");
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

/// Publishes the kernel's status as the component `kernel`: at each change of what it runs,
/// and every [`STATUS`].
async fn publish_status(inner: Weak<Inner>) {
    let Some(changed) = inner.upgrade().map(|kernel| kernel.changed.clone()) else {
        return;
    };
    let mut published = None;
    loop {
        let Some(kernel) = inner.upgrade() else {
            return;
        };
        let status = kernel.status();
        if published.as_ref() != Some(&status) {
            match As(&kernel, native::KERNEL).publish(&status).await {
                Ok(_) => published = Some(status),
                Err(error) => tracing::debug!("publishing the status failed: {error}"),
            }
        }
        drop(kernel);
        tokio::select! {
            () = changed.notified() => {}
            () = tokio::time::sleep(STATUS) => published = None,
        }
    }
}

/// Publishes each line `lines` carries as the component `kernel`, a batch at a time.
async fn publish_diagnostics(inner: Weak<Inner>, mut lines: mpsc::UnboundedReceiver<Diagnostic>) {
    let mut batch = Vec::with_capacity(LINES);
    while lines.recv_many(&mut batch, LINES).await > 0 {
        let Some(kernel) = inner.upgrade() else {
            return;
        };
        for diagnostic in batch.drain(..) {
            if let Err(error) = As(&kernel, native::KERNEL).publish(&diagnostic).await {
                tracing::debug!("publishing a diagnostic failed: {error}");
            }
        }
    }
}

/// Answers each question the store's collector asks before a sweep: first removes the tags
/// whose time has passed; then, on a store host, protects the hashes `log` names, asked as the
/// component `blob`, and skips the sweep where `log` does not answer.
async fn protect(inner: Weak<Inner>, mut asked: mpsc::Receiver<Protect>) {
    while let Some(answer) = asked.recv().await {
        let Some(kernel) = inner.upgrade() else {
            return;
        };
        let protected = protected(&kernel).await;
        if let Err(error) = &protected {
            tracing::debug!("the collector skips its sweep: {error}");
        }
        drop(answer.send(protected.ok()));
    }
}

/// Returns the hashes the collector protects beside the tags.
async fn protected(kernel: &Inner) -> Result<HashSet<iroh_blobs::Hash>> {
    kernel.store.expire().await?;
    let store_host = kernel
        .declaration()
        .is_some_and(|declaration| declaration.stores().contains(&kernel.host.as_str()));
    if !store_host {
        return Ok(HashSet::new());
    }
    let hashes = kernel.store.hashes().await?;
    let named = As(kernel, native::BLOB)
        .send(log::Named(hashes.clone()))
        .await?;
    Ok(hashes
        .into_iter()
        .zip(named)
        .filter(|(_, named)| *named)
        .map(|(hash, _)| iroh_blobs::Hash::from_bytes(hash.0))
        .collect())
}
