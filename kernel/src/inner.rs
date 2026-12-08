//! [`Inner`]: a kernel's state, and the one operation it performs: delivering a request from a
//! principal to a component's export, where a route binds it.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use identity::paseto;
use identity::{Credential, EndpointId, Host};
use locket::declaration::{Declaration, HostId, Signed, Source};
use locket::interface::{HTTP_HANDLER, KEYVALUE_STORE};
use locket::kernel::{Declare, Diagnostic, State, Status};
use locket::native::{self, Request as _};
use locket::{Error, Event as _, Name, Placement, Principal, Result};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use wasmtime::component::{Accessor, Instance, Linker};

use crate::instance::{Backoff, Jobs, Slot};
use crate::link::{Message, Target};
use crate::store::{Protect, Room, Store};
use crate::web::Vendor;
use crate::wire::{self, Inbound, Stream};
use crate::{Builder, Clock, Directories, Events, Kernel, Native, Wire, proc, state, web};

/// How often the kernel publishes its status while nothing changes.
const STATUS: Duration = Duration::from_secs(60);

/// A kernel's state.
pub(crate) struct Inner {
    me: Weak<Inner>,
    pub(crate) credential: Credential<Host>,
    /// The host's name.
    pub(crate) host: Name,
    wire: Arc<dyn Wire>,
    pub(crate) store: Store,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) seed: Option<u64>,
    /// Whether each line of a component's standard error, and each end of an instance, is also
    /// written to this process's standard error.
    stderr: bool,
    pub(crate) directories: Directories,
    /// The declaration applied.
    applied: watch::Sender<Option<Arc<Declaration>>>,
    /// The declaration kept: the newest declared, whose serial a declaration handed after it is
    /// compared with.
    kept: Mutex<Option<Arc<Declaration>>>,
    /// Held while a declaration is compared with the one applied, kept and applied.
    declaring: Mutex<()>,
    slots: Mutex<BTreeMap<Name, Slot>>,
    /// The native components, by name.
    pub(crate) natives: BTreeMap<String, Arc<dyn Native>>,
    /// The stand-ins for the vendors' hosts `wasi:http/client` reaches, where the kernel stands
    /// in for the internet.
    pub(crate) vendors: Option<Arc<BTreeMap<String, Vendor>>>,
    /// Notified at each change of what the kernel runs.
    pub(crate) changed: Arc<Notify>,
    /// The lines its components write to standard error, and why their instances end.
    diagnostics: mpsc::UnboundedSender<Diagnostic>,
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

impl Inner {
    /// Starts the kernel `builder` states: opens its store, listens on its wire, and applies the
    /// declaration it keeps.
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
            natives,
            seed,
            release,
            memory,
            collect,
            stderr,
            vendors,
        } = builder;
        let own = directories.state.join(native::KERNEL);
        std::fs::create_dir_all(&own)?;
        let (questions, asked) = mpsc::channel(1);
        let room = match memory {
            Some(free) => Room::Memory(free),
            None => Room::Disk(own.join("blobs")),
        };
        let store = Store::open(room, wire.clone(), clock.clone(), questions, collect).await?;
        if let Some(release) = &release {
            store.release(release).await?;
        }
        let host = credential.names().host.clone();
        let (diagnostics, lines) = mpsc::unbounded_channel();
        let inner = Arc::new_cyclic(|me: &Weak<Inner>| {
            let own: [Arc<dyn Native>; 2] =
                [Arc::new(Own(me.clone())), Arc::new(proc::Runner(proc))];
            let natives = own.into_iter().chain(natives);
            Inner {
                me: me.clone(),
                credential,
                host,
                wire,
                store,
                clock,
                seed,
                stderr,
                directories,
                applied: watch::Sender::new(None),
                kept: Mutex::default(),
                declaring: Mutex::default(),
                slots: Mutex::default(),
                natives: natives
                    .map(|native| (native.name().to_owned(), native))
                    .collect(),
                vendors: vendors.map(Arc::new),
                changed: Arc::default(),
                diagnostics,
                tasks: Mutex::default(),
            }
        });
        for native in inner.natives.values() {
            native.start(Kernel::given(&inner));
        }
        inner.wire.listen(Inbound(Arc::downgrade(&inner)));
        if let Ok(bytes) = std::fs::read(inner.kept())
            && let Ok(signed) = locket::decode::<Signed>(&bytes)
            && let Err(error) = inner.declare(signed)
        {
            tracing::warn!("the declaration kept does not apply: {error}");
        }
        let me = Arc::downgrade(&inner);
        *lock(&inner.tasks) = vec![
            tokio::spawn(protect(me.clone(), asked)),
            tokio::spawn(read_declarations(me.clone())),
            tokio::spawn(publish_status(me.clone(), inner.changed.clone())),
            tokio::spawn(publish_diagnostics(me, lines)),
        ];
        Ok(inner)
    }

    /// Stops every instance and every task of the kernel, and closes its store.
    pub(crate) fn stop(&self) {
        for task in std::mem::take(&mut *lock(&self.tasks)) {
            task.abort();
        }
        drop(std::mem::take(&mut *lock(&self.slots)));
        let store = self.store.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { store.shutdown().await });
        }
    }

    /// Takes `line`, which the component `component` wrote to standard error or which tells why
    /// its instance ended: publishes it on `locket:diagnostic`, and writes it to this process's
    /// standard error as `<host>/<component>: <line>` where the kernel is built to.
    pub(crate) fn diagnostic(&self, component: &Name, line: &str) {
        if self.stderr {
            eprintln!("{}/{component}: {line}", self.host);
        }
        drop(self.diagnostics.send(Diagnostic {
            host: self.host.clone(),
            component: component.clone(),
            line: line.to_owned(),
        }));
    }

    /// Returns the topics of the native component the declaration routes the kernel's import of
    /// `locket:keyvalue/store` to, where it has one.
    fn events(&self) -> Option<Arc<dyn Events>> {
        let declaration = self.declaration()?;
        let log = declaration.route(native::KERNEL, KEYVALUE_STORE)?;
        self.natives.get(log)?.events()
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

    /// Applies `signed` where the locket's key signed it and its serial is above the one kept,
    /// keeps it on disk, and tells each native component. The declaration kept, handed again,
    /// changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the locket's key did not sign a declaration, or its
    /// serial is not above the one kept.
    pub(crate) fn declare(&self, signed: Signed) -> Result<()> {
        let declaration = self.open(&signed)?;
        let _declaring = lock(&self.declaring);
        if lock(&self.kept).as_deref() == Some(&declaration) {
            return Ok(());
        }
        self.newer(&declaration)?;
        let declaration = Arc::new(declaration);
        let bytes = locket::encode(&signed);
        let written = identity::file::write(self.kept(), 0o600, |file| {
            io::Write::write_all(file, &bytes)
        });
        if let Err(error) = written {
            tracing::warn!("keeping the declaration failed: {error}");
        }
        *lock(&self.kept) = Some(declaration.clone());
        self.put(declaration);
        Ok(())
    }

    /// Applies `signed` as [`Inner::declare`] does, and keeps it neither on disk nor as the
    /// declaration a later one's serial is compared with. The declaration kept, applied so,
    /// replaces one applied without being kept.
    ///
    /// # Errors
    ///
    /// As [`Inner::declare`].
    pub(crate) fn apply(&self, signed: Signed) -> Result<()> {
        let declaration = self.open(&signed)?;
        let _declaring = lock(&self.declaring);
        if lock(&self.kept).as_deref() != Some(&declaration) {
            self.newer(&declaration)?;
        }
        self.put(Arc::new(declaration));
        Ok(())
    }

    /// Returns the declaration `signed` holds, where the locket's key signed it.
    fn open(&self, signed: &Signed) -> Result<Declaration> {
        let declaration = self.credential.locket().open(signed);
        declaration.map_err(|error| Error::Reject(format!("no declaration of the locket: {error}")))
    }

    /// Refuses `declaration` where its serial is not above the one kept.
    fn newer(&self, declaration: &Declaration) -> Result<()> {
        match lock(&self.kept).as_deref() {
            Some(held) if declaration.serial <= held.serial => Err(Error::Reject(
                "the declaration's serial is not above the one held".into(),
            )),
            _ => Ok(()),
        }
    }

    /// Runs `declaration`, where it is not the one applied, and tells each native component.
    fn put(&self, declaration: Arc<Declaration>) {
        if self.declaration().as_ref() == Some(&declaration) {
            return;
        }
        self.applied.send_replace(Some(declaration.clone()));
        for native in self.natives.values() {
            native.apply(declaration.clone());
        }
        self.run(&declaration);
    }

    /// Returns what the kernel runs.
    pub(crate) fn status(&self) -> Status {
        let declaration = self.declaration();
        let slots = lock(&self.slots);
        let placed = declaration
            .iter()
            .flat_map(|declaration| &declaration.components)
            .filter(|(_, component)| component.runs_on(&self.host));
        let components = placed
            .map(|(name, component)| {
                let state = match (&component.source, slots.get(name)) {
                    (Source::Native, _) if self.natives.contains_key(name.as_str()) => {
                        State::Running
                    }
                    (Source::Native, _) => State::Waiting("not native to this kernel".into()),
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

    /// Runs what `declaration` places on this host: starts each component of WebAssembly that is
    /// not running as it states, and stops each it no longer places.
    fn run(&self, declaration: &Arc<Declaration>) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let placed: BTreeMap<_, _> = declaration
            .components
            .iter()
            .filter(|(_, component)| component.runs_on(&self.host))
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

    /// Returns the host the declaration lists with the key of the kernel `peer`.
    fn host_of(&self, peer: EndpointId) -> Option<String> {
        let declaration = self.declaration()?;
        let mut hosts = declaration.hosts.iter();
        let (host, _) = hosts.find(|(_, host)| host.id == HostId::from(peer))?;
        Some(host.to_string())
    }

    /// Returns the principal of `component` on the kernel `peer`: the component on the host the
    /// declaration lists with `peer`'s key, or anonymous.
    fn principal_of(&self, peer: EndpointId, component: &str) -> Principal {
        match self.host_of(peer) {
            Some(host) => Principal::Component(Placement {
                component: component.to_owned(),
                host,
            }),
            None => Principal::Anonymous,
        }
    }

    /// Returns the export `interface` of `component`, as the component `sender` of this host
    /// reaches it, on `host` or where the declaration chooses.
    pub(crate) fn export(
        &self,
        sender: &str,
        component: &str,
        interface: &str,
        host: Option<&str>,
    ) -> Result<Arc<dyn Target>> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        if !declaration.components.contains_key(component) {
            return Err(Error::Reject(format!("no component `{component}`")));
        }
        Ok(Arc::new(Routed {
            inner: self.me.clone(),
            sender: sender.to_owned(),
            interface: interface.to_owned(),
            target: Some(component.to_owned()),
            host: host.map(str::to_owned),
        }))
    }

    /// Returns the target of the import `interface` of the component `sender` of this host:
    /// whichever component the newest declaration routes it to, where that runs.
    pub(crate) fn route(&self, sender: &str, interface: &str) -> Arc<dyn Target> {
        Arc::new(Routed {
            inner: self.me.clone(),
            sender: sender.to_owned(),
            interface: interface.to_owned(),
            target: None,
            host: None,
        })
    }

    /// Sends `message` as `request` from a component of this host: to `host`, or to the host the
    /// declaration chooses.
    async fn request(
        &self,
        host: Option<&str>,
        request: wire::Request,
        message: Message,
    ) -> Result<Message> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let host = match host {
            Some(host) => host,
            None => declaration
                .host(&request.target, &self.host)
                .ok_or_else(|| Error::Reject(format!("no host runs `{}`", request.target)))?,
        };
        if self.host == host {
            let principal = Principal::Component(Placement {
                component: request.sender.clone(),
                host: self.host.to_string(),
            });
            return self.deliver(principal, request, message).await;
        }
        let peer = declaration.hosts.get(host).map(|host| host.id.into());
        let peer = peer.ok_or_else(|| Error::Reject(format!("no host `{host}`")))?;
        self.wire.call(peer, request, message).await
    }

    /// Answers `request` from the kernel `peer`, where the declaration admits it. A declaration
    /// handed to this kernel is admitted from anyone: its signature is its authority.
    pub(crate) async fn inbound(
        &self,
        peer: EndpointId,
        request: wire::Request,
        message: Message,
    ) -> Result<Message> {
        let principal = self.principal_of(peer, &request.sender);
        let declaring = request.target == native::KERNEL && request.interface == Declare::INTERFACE;
        let admitted = self.declaration().is_some_and(|declaration| {
            declaration.admits(&principal, &request.target, &request.interface)
        });
        if !(admitted || declaring) {
            return Err(Error::Reject(format!(
                "{principal} may not send `{}` to `{}`",
                request.interface, request.target
            )));
        }
        self.deliver(principal, request, message).await
    }

    /// Serves `stream` of iroh-blobs' protocol from the kernel `peer`, where the declaration
    /// lists its host.
    pub(crate) async fn inbound_blobs(&self, peer: EndpointId, stream: Stream) {
        if self.host_of(peer).is_some() {
            self.store.serve(stream).await;
        }
    }

    /// Delivers `message` from `principal` as `request` to its target on this host: a native
    /// component's handler, or an instance's export.
    async fn deliver(
        &self,
        principal: Principal,
        request: wire::Request,
        message: Message,
    ) -> Result<Message> {
        if let Some(native) = self.natives.get(&request.target) {
            return native.handle(principal, message).await;
        }
        let jobs = self.jobs(&request.target)?;
        if request.interface == HTTP_HANDLER {
            return web::serve(&jobs, message).await;
        }
        jobs.export(request.interface, request.function, message)
            .await
    }

    /// Returns the ids of the store hosts.
    pub(crate) fn stores(&self) -> Vec<EndpointId> {
        let Some(declaration) = self.declaration() else {
            return Vec::new();
        };
        let hosts = declaration.stores().into_iter();
        let hosts = hosts.filter_map(|host| declaration.hosts.get(host));
        hosts.map(|host| host.id.into()).collect()
    }

    /// Returns the jobs of `target`'s instance on this kernel.
    fn jobs(&self, target: &str) -> Result<Jobs> {
        let slots = lock(&self.slots);
        let slot = slots.get(target);
        slot.map(Slot::jobs)
            .ok_or_else(|| Error::Retry(format!("`{target}` does not run here")))
    }

    /// Runs `f` in this host's instance of `component`.
    pub(crate) async fn with<R, F>(&self, component: &str, f: F) -> Result<R>
    where
        R: Send + 'static,
        F: for<'a> FnOnce(
                &'a Accessor<state::State>,
                &'a Instance,
            ) -> BoxFuture<'a, wasmtime::Result<R>>
            + Send
            + 'static,
    {
        self.jobs(component)?.with(f).await
    }

    /// Answers the `wasi:http` request `request` from the component `component` of this host,
    /// routed by its authority to the component that serves the name: from the person its
    /// bearer token names, or from anyone.
    pub(crate) async fn route_http(
        &self,
        component: &str,
        mut request: web::HttpRequest,
    ) -> std::result::Result<web::HttpResponse, wasmtime_wasi_http::Error> {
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
        let head = wire::Request {
            sender: component.to_owned(),
            target: target.to_owned(),
            interface: HTTP_HANDLER.to_owned(),
            function: "handle".to_owned(),
        };
        let response = self.request(None, head, web::message_of(request)).await;
        web::response_of(response.map_err(web::unreachable)?)
    }
}

/// The target of an import or of [`Kernel::export`](crate::Kernel::export): a component's export,
/// reached from a component of this host where the declaration places it.
struct Routed {
    inner: Weak<Inner>,
    sender: String,
    interface: String,
    /// The component, or `None` for whichever the newest declaration routes the import to.
    target: Option<String>,
    /// The host, or `None` for whichever the declaration chooses.
    host: Option<String>,
}

impl Target for Routed {
    fn call(&self, function: &str, message: Message) -> BoxFuture<'static, Result<Message>> {
        let (inner, host) = (self.inner.clone(), self.host.clone());
        let (sender, interface, target) = (
            self.sender.clone(),
            self.interface.clone(),
            self.target.clone(),
        );
        let function = function.to_owned();
        Box::pin(async move {
            let inner = inner
                .upgrade()
                .ok_or_else(|| Error::Retry("kernel stopped".into()))?;
            let target = match target {
                Some(target) => target,
                None => {
                    let declaration = inner.declaration().ok_or_else(undeclared)?;
                    let routed = declaration.route(&sender, &interface).map(str::to_owned);
                    routed.ok_or_else(|| {
                        Error::Reject(format!("no route for `{interface}` from `{sender}`"))
                    })?
                }
            };
            let request = wire::Request {
                sender,
                target,
                interface,
                function,
            };
            inner.request(host.as_deref(), request, message).await
        })
    }
}

/// The native component `kernel`: it is handed declarations, and serves the types every
/// interface between components shares.
struct Own(Weak<Inner>);

impl Native for Own {
    fn name(&self) -> &str {
        native::KERNEL
    }

    fn link(
        &self,
        linker: &mut Linker<state::State>,
        _: &Placement,
        _: &Declaration,
    ) -> wasmtime::Result<()> {
        linker.instance(locket::interface::COMPONENT_TYPES)?;
        Ok(())
    }

    fn handle(&self, _: Principal, request: Message) -> BoxFuture<'static, Result<Message>> {
        let inner = self.0.clone();
        Box::pin(async move {
            let inner = inner
                .upgrade()
                .ok_or_else(|| Error::Retry("kernel stopped".into()))?;
            let Declare(signed) = locket::decode(&request.bytes)?;
            inner.declare(signed)?;
            Ok(Message::of(&()))
        })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Applies each newer declaration published on `locket:declaration`, read as the component
/// `kernel` through the log's [`Events`] once the declaration routes to it.
async fn read_declarations(inner: Weak<Inner>) {
    let mut backoff = Backoff::new();
    loop {
        let Some(kernel) = inner.upgrade() else {
            return;
        };
        let mut applied = kernel.applied.subscribe();
        let events = kernel.events();
        drop(kernel);
        let Some(events) = events else {
            if applied.changed().await.is_err() {
                return;
            }
            continue;
        };
        let mut published = events.watch(native::KERNEL, &Signed::TOPIC);
        while let Some((_, value)) = published.next().await {
            backoff.reset();
            let Some(kernel) = inner.upgrade() else {
                return;
            };
            let signed = value.map(|value| locket::decode::<Signed>(&value));
            if let Some(Err(error)) = signed.map(|signed| kernel.declare(signed?)) {
                tracing::debug!("the declaration published does not apply: {error}");
            }
        }
        tokio::time::sleep(backoff.next()).await;
    }
}

/// Publishes the kernel's status on `locket:status` as the component `kernel`: at each change of
/// what it runs, again with backoff while publishing fails, and every [`STATUS`].
async fn publish_status(inner: Weak<Inner>, changed: Arc<Notify>) {
    let mut published = None;
    let mut backoff = Backoff::new();
    loop {
        let Some(kernel) = inner.upgrade() else {
            return;
        };
        let status = kernel.status();
        let events = kernel
            .events()
            .filter(|_| published.as_ref() != Some(&status));
        let mut wait = STATUS;
        if let Some(events) = events {
            let value = Some(locket::encode(&status));
            let set = events.set(native::KERNEL, &Status::TOPIC, &kernel.host, value);
            drop(kernel);
            match set.await {
                Ok(()) => {
                    published = Some(status);
                    backoff.reset();
                }
                Err(error) => {
                    tracing::debug!("publishing the status failed: {error}");
                    wait = backoff.next();
                }
            }
        } else {
            drop(kernel);
        }
        tokio::select! {
            () = changed.notified() => {}
            () = tokio::time::sleep(wait) => published = None,
        }
    }
}

/// Publishes each diagnostic `lines` carries on `locket:diagnostic` as the component `kernel`,
/// where the declaration routes to the log.
async fn publish_diagnostics(inner: Weak<Inner>, mut lines: mpsc::UnboundedReceiver<Diagnostic>) {
    while let Some(diagnostic) = lines.recv().await {
        let Some(kernel) = inner.upgrade() else {
            return;
        };
        let Some(events) = kernel.events() else {
            continue;
        };
        drop(kernel);
        let value = Some(locket::encode(&diagnostic));
        if let Err(error) = events
            .set(native::KERNEL, &Diagnostic::TOPIC, "", value)
            .await
        {
            tracing::debug!("publishing a diagnostic failed: {error}");
        }
    }
}

/// Answers each question the store's collector asks before a sweep.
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

/// Removes the tags whose time has passed, and returns the hashes the collector protects beside
/// the tags: none on a host that is no store host; on a store host, the keep-set stated and the
/// newest declaration's components.
///
/// # Errors
///
/// Returns why the sweep is skipped: the store fails, or a store host has no keep-set stated or
/// its keep-set fails.
async fn protected(kernel: &Inner) -> Result<HashSet<iroh_blobs::Hash>> {
    kernel.store.expire().await?;
    let Some(declaration) = kernel.declaration() else {
        return Ok(HashSet::new());
    };
    if !declaration.stores().contains(&kernel.host.as_str()) {
        return Ok(HashSet::new());
    }
    let kept = kernel.store.kept();
    let kept = kept.ok_or_else(|| Error::Retry("no keep-set is stated".into()))?;
    let components = declaration.blobs().into_iter().map(|object| object.hash);
    let hashes = kept().await?.into_iter().chain(components);
    Ok(hashes
        .map(|hash| iroh_blobs::Hash::from_bytes(hash.0))
        .collect())
}

/// Returns the error of a request a kernel cannot route before it holds a declaration.
fn undeclared() -> Error {
    Error::Retry("no declaration".into())
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
