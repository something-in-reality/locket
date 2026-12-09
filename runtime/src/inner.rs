//! [`Inner`]: a kernel's state, and the one operation it performs: delivering a request from a
//! principal to a component's export, where the declaration admits it.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use identity::{Credential, EndpointId, Host};
use schema::declaration::{Declaration, Signed, Source};
use schema::interface::{
    HTTP_HANDLER, KEYVALUE_STORE, KEYVALUE_WATCHER, MESSAGING_INCOMING_HANDLER,
};
use schema::kernel::{Declare, Diagnostic, State, Status};
use schema::native::{self, Request as _};
use schema::{Error, Event as _, Hash, Name, Placement, Principal, Result};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;

use crate::instance::{Jobs, Slot, backoff};
use crate::link::Target;
use crate::native::{Handling, Linked};
#[cfg(feature = "test-utils")]
use crate::web::Vendor;
use crate::wire::{self, Inbound, Stream};
use crate::{
    Builder, Clock, Directories, Events, Function, Handler, Message, Native, Store, Wire, bindings,
    proc, web,
};

/// How often the kernel publishes its status while nothing changes.
const STATUS: Duration = Duration::from_secs(60);

/// A message whose value is the postcard of its values' tuple.
type Raw = Message<Vec<u8>>;

/// A kernel's state.
pub(crate) struct Inner {
    me: Weak<Inner>,
    pub(crate) credential: Credential<Host>,
    /// The host's name.
    pub(crate) host: Name,
    wire: Arc<dyn Wire>,
    store: Option<Arc<dyn Store>>,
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
    pub(crate) natives: BTreeMap<&'static str, Arc<dyn Linked>>,
    /// The stand-ins for the vendors' hosts `wasi:http/client` reaches, where the kernel stands
    /// in for the internet.
    #[cfg(feature = "test-utils")]
    pub(crate) vendors: Option<Arc<BTreeMap<String, Vendor>>>,
    /// Notified at each change of what the kernel runs.
    pub(crate) changed: Arc<Notify>,
    /// The lines its components write to standard error, and why their instances end.
    diagnostics: mpsc::UnboundedSender<Diagnostic>,
    /// The kernel's own tasks, aborted once it is dropped.
    tasks: Mutex<JoinSet<()>>,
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
    /// Starts the kernel `builder` states: listens on its wire, and applies the declaration it
    /// keeps.
    ///
    /// # Errors
    ///
    /// Returns the error of the kernel's state directory that is not made.
    pub(crate) fn start(builder: Builder) -> io::Result<Arc<Inner>> {
        let Builder {
            kernel,
            credential,
            wire,
            directories,
            proc,
            clock,
            natives,
            store,
            seed,
            stderr,
            #[cfg(feature = "test-utils")]
            vendors,
        } = builder;
        std::fs::create_dir_all(directories.state.join(native::KERNEL))?;
        let host = credential.names().host.clone();
        let (diagnostics, lines) = mpsc::unbounded_channel();
        let inner = Arc::new_cyclic(|me: &Weak<Inner>| {
            drop(kernel.0.inner.set(me.clone()));
            let own: [Arc<dyn Linked>; 2] = [
                Arc::new(Handling(Own(me.clone()))),
                Arc::new(crate::native::Linking(proc::Runner(proc))),
            ];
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
                natives: natives.map(|native| (native.name(), native)).collect(),
                #[cfg(feature = "test-utils")]
                vendors: vendors.map(Arc::new),
                changed: Arc::default(),
                diagnostics,
                tasks: Mutex::default(),
            }
        });
        inner.wire.listen(Inbound(Arc::downgrade(&inner)));
        if let Ok(bytes) = std::fs::read(inner.kept())
            && let Ok(signed) = schema::decode::<Signed>(&bytes)
            && let Err(error) = inner.declare(signed)
        {
            tracing::warn!("the declaration kept does not apply: {error}");
        }
        let me = Arc::downgrade(&inner);
        {
            let mut tasks = lock(&inner.tasks);
            tasks.spawn(read_declarations(me.clone()));
            tasks.spawn(publish_status(me.clone(), inner.changed.clone()));
            tasks.spawn(publish_diagnostics(me, lines));
        }
        Ok(inner)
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
        let bytes = schema::encode(&signed);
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
        let declaration = signed.open(&self.credential.locket());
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
            native.apply(&declaration);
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
    fn host_of(&self, peer: EndpointId) -> Option<Name> {
        let declaration = self.declaration()?;
        let mut hosts = declaration.hosts.iter();
        let (host, _) = hosts.find(|(_, host)| EndpointId::from(host.id) == peer)?;
        Some(host.clone())
    }

    /// Returns the endpoint of the kernel of `host`.
    fn peer(declaration: &Declaration, host: &str) -> Result<EndpointId> {
        let peer = declaration.hosts.get(host).map(|host| host.id.into());
        peer.ok_or_else(|| Error::Reject(format!("no host `{host}`")))
    }

    /// Returns the principal of the component `sender` of this host.
    fn local(&self, sender: &str) -> Result<Principal> {
        Ok(Principal::Component(Placement {
            component: sender.parse()?,
            host: self.host.clone(),
        }))
    }

    /// Admits a request from `principal` to `interface` of `target`: where the declaration admits
    /// it, or where it hands this kernel a declaration, whose signature is its authority.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where it is not admitted.
    fn admit(&self, principal: &Principal, target: &str, interface: &str) -> Result<()> {
        let declaring = target == native::KERNEL && interface == Declare::INTERFACE;
        let admitted = self
            .declaration()
            .is_some_and(|declaration| declaration.admits(principal, target, interface));
        if admitted || declaring {
            return Ok(());
        }
        Err(Error::Reject(format!(
            "{principal} may not send `{interface}` to `{target}`"
        )))
    }

    /// Returns the component the declaration routes the import `interface` of `sender` to.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel holds no declaration, and [`Error::Reject`]
    /// where no one component serves the import.
    pub(crate) fn target(&self, sender: &str, interface: &str) -> Result<String> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let target = declaration.route(sender, interface).map(str::to_owned);
        target.ok_or_else(|| Error::Reject(format!("no route for `{interface}` from `{sender}`")))
    }

    /// Sends `message` from the component `sender` of this host to `function`: on `host`, or on
    /// the host the declaration chooses.
    pub(crate) async fn send(
        &self,
        sender: &str,
        function: Function<'_>,
        host: Option<&Name>,
        message: Raw,
    ) -> Result<Raw> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let target: Name = function.component.parse()?;
        if !declaration.components.contains_key(&target) {
            return Err(Error::Reject(format!("no component `{target}`")));
        }
        let host = match host {
            Some(host) => host.as_str(),
            None => declaration
                .host(&target, &self.host)
                .ok_or_else(|| Error::Reject(format!("no host runs `{target}`")))?,
        };
        let request = wire::Request {
            sender: sender.parse()?,
            target,
            interface: function.interface.to_owned(),
            function: function.name.to_owned(),
        };
        if self.host == host {
            let principal = self.local(sender)?;
            return self.deliver(principal, request, message).await;
        }
        let peer = Inner::peer(&declaration, host)?;
        self.wire.call(peer, request, message).await
    }

    /// Returns whether `peer`'s key is the locket's: the operator's endpoint.
    fn operator(&self, peer: EndpointId) -> bool {
        peer.as_bytes() == self.credential.locket().as_bytes()
    }

    /// Returns whether `peer` is a member: the declaration lists its key, or its key is the
    /// locket's.
    pub(crate) fn member(&self, peer: EndpointId) -> bool {
        self.operator(peer) || self.host_of(peer).is_some()
    }

    /// Answers `request` from the endpoint `peer`: its sender on the host the declaration lists
    /// with the peer's key, the operator where the peer's key is the locket's, or anonymous.
    pub(crate) async fn inbound(
        &self,
        peer: EndpointId,
        request: wire::Request,
        message: Raw,
    ) -> Result<Raw> {
        let principal = match self.host_of(peer) {
            Some(host) => Principal::Component(Placement {
                component: request.sender.clone(),
                host,
            }),
            None if self.operator(peer) => Principal::Operator,
            None => Principal::Anonymous,
        };
        self.deliver(principal, request, message).await
    }

    /// Serves `stream` of iroh-blobs' protocol, which a member opened, on the host's store.
    pub(crate) async fn inbound_blobs(&self, stream: Stream) {
        if let Some(store) = &self.store {
            store.serve(stream).await;
        }
    }

    /// Delivers `message` from `principal` as `request` to its target on this host, where the
    /// declaration admits it: a native component's handler, or an instance's export.
    async fn deliver(
        &self,
        principal: Principal,
        request: wire::Request,
        message: Raw,
    ) -> Result<Raw> {
        self.admit(&principal, &request.target, &request.interface)?;
        if let Some(native) = self.natives.get(request.target.as_str()) {
            return native.handle(principal, &request, message).await;
        }
        let jobs = self.jobs(&request.target)?;
        if request.interface == HTTP_HANDLER {
            return web::serve(&jobs, message).await;
        }
        jobs.export(request.interface, request.function, message)
            .await
    }

    /// Tells this host's instance of `watcher` a change of `bucket`, from the component `sender`
    /// of this host, where the declaration admits it.
    pub(crate) async fn tell(
        &self,
        sender: &str,
        watcher: &Name,
        bucket: bindings::Bucket,
        key: String,
        value: Option<Vec<u8>>,
    ) -> Result<()> {
        self.admit(&self.local(sender)?, watcher, KEYVALUE_WATCHER)?;
        self.jobs(watcher)?.tell(bucket, key, value).await
    }

    /// Hands this host's instance of `consumer` `message`, from the component `sender` of this
    /// host, where the declaration admits it.
    pub(crate) async fn hand(
        &self,
        sender: &str,
        consumer: &Name,
        message: bindings::Message,
    ) -> Result<std::result::Result<(), String>> {
        self.admit(&self.local(sender)?, consumer, MESSAGING_INCOMING_HANDLER)?;
        self.jobs(consumer)?.hand(message).await
    }

    /// Returns the bytes of the blob `hash` from the host's store.
    pub(crate) fn read(&self, hash: Hash) -> BoxFuture<'static, Result<Bytes>> {
        match &self.store {
            Some(store) => store.read(hash),
            None => Box::pin(async { Err(Error::Retry("the kernel has no blob store".into())) }),
        }
    }

    /// Opens a stream of iroh-blobs' protocol to the store of `host`.
    pub(crate) async fn blobs(&self, host: &Name) -> Result<Stream> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let peer = Inner::peer(&declaration, host)?;
        self.wire.blobs(peer).await
    }

    /// Returns the jobs of `target`'s instance on this kernel.
    fn jobs(&self, target: &str) -> Result<Jobs> {
        let slots = lock(&self.slots);
        let slot = slots.get(target);
        slot.map(Slot::jobs)
            .ok_or_else(|| Error::Retry(format!("`{target}` does not run here")))
    }

    /// Returns the target of the import `interface` of the component `sender` of this host:
    /// whichever component the newest declaration routes it to, where that runs.
    pub(crate) fn route(&self, sender: &Name, interface: &str) -> Arc<dyn Target> {
        Arc::new(Routed {
            inner: self.me.clone(),
            sender: sender.clone(),
            interface: interface.to_owned(),
        })
    }

    /// Answers the `wasi:http` request `request` from the component `component` of this host,
    /// routed by its authority to the component that serves the name.
    pub(crate) async fn route_http(
        &self,
        component: &Name,
        request: web::HttpRequest,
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
        let function = Function {
            component: target,
            interface: HTTP_HANDLER,
            name: "handle",
        };
        let response = self
            .send(component, function, None, web::message_of(request))
            .await;
        web::response_of(response.map_err(web::unreachable)?)
    }
}

/// The target of an import: whichever component the newest declaration routes it to, reached
/// from a component of this host where the declaration places it.
struct Routed {
    inner: Weak<Inner>,
    sender: Name,
    interface: String,
}

impl Target for Routed {
    fn call(&self, function: &str, message: Raw) -> BoxFuture<'static, Result<Raw>> {
        let (inner, sender, interface) = (
            self.inner.clone(),
            self.sender.clone(),
            self.interface.clone(),
        );
        let function = function.to_owned();
        Box::pin(async move {
            let inner = inner
                .upgrade()
                .ok_or_else(|| Error::Retry("kernel stopped".into()))?;
            let target = inner.target(&sender, &interface)?;
            let function = Function {
                component: &target,
                interface: &interface,
                name: &function,
            };
            inner.send(&sender, function, None, message).await
        })
    }
}

/// The native component `kernel`: it is handed declarations, and serves the types every
/// interface between components shares.
struct Own(Weak<Inner>);

impl Native for Own {
    const NAME: &'static str = native::KERNEL;

    fn link(&self, importer: &mut crate::Importer<'_>) -> wasmtime::Result<()> {
        importer
            .linker
            .instance(schema::interface::COMPONENT_TYPES)?;
        Ok(())
    }
}

impl Handler for Own {
    type Request = Declare;

    fn handle(
        &self,
        _: Principal,
        request: Message<Declare>,
    ) -> BoxFuture<'static, Result<Message<()>>> {
        let inner = self.0.clone();
        Box::pin(async move {
            let inner = inner
                .upgrade()
                .ok_or_else(|| Error::Retry("kernel stopped".into()))?;
            let Declare(signed) = request.value;
            inner.declare(signed)?;
            Ok(Message::from(()))
        })
    }
}

/// Applies each newer declaration published on `locket:declaration`, read as the component
/// `kernel` through the log's [`Events`] once the declaration routes to it.
async fn read_declarations(inner: Weak<Inner>) {
    let mut failures = 0;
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
            failures = 0;
            let Some(kernel) = inner.upgrade() else {
                return;
            };
            let signed = value.map(|value| schema::decode::<Signed>(&value));
            if let Some(Err(error)) = signed.map(|signed| kernel.declare(signed?)) {
                tracing::debug!("the declaration published does not apply: {error}");
            }
        }
        failures += 1;
        tokio::time::sleep(backoff(failures)).await;
    }
}

/// Publishes the kernel's status on `locket:status` as the component `kernel`: at each change of
/// what it runs, again with backoff while publishing fails, and every [`STATUS`].
async fn publish_status(inner: Weak<Inner>, changed: Arc<Notify>) {
    let mut published = None;
    let mut failures = 0;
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
            let value = Some(schema::encode(&status));
            let set = events.set(native::KERNEL, &Status::TOPIC, &kernel.host, value);
            drop(kernel);
            match set.await {
                Ok(()) => {
                    published = Some(status);
                    failures = 0;
                }
                Err(error) => {
                    tracing::debug!("publishing the status failed: {error}");
                    failures += 1;
                    wait = backoff(failures);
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
        let value = Some(schema::encode(&diagnostic));
        if let Err(error) = events
            .set(native::KERNEL, &Diagnostic::TOPIC, "", value)
            .await
        {
            tracing::debug!("publishing a diagnostic failed: {error}");
        }
    }
}

/// Returns the error of a request a kernel cannot route before it holds a declaration.
fn undeclared() -> Error {
    Error::Retry("no declaration".into())
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use identity::{Names, Root, Seed};
    use schema::declaration::{Grants, Host, Platform};
    use schema::ssh::Session;

    use super::*;
    use crate::wire::Request as Head;
    use crate::{Kernel, Message};

    /// A wire that reaches no peer, and keeps what it is to hand each request that arrives.
    struct Fake {
        id: EndpointId,
        inbound: Arc<Mutex<Option<Inbound>>>,
    }

    impl Wire for Fake {
        fn id(&self) -> EndpointId {
            self.id
        }

        fn listen(&self, inbound: Inbound) {
            *lock(&self.inbound) = Some(inbound);
        }

        fn call(&self, _: EndpointId, _: Head, _: Raw) -> BoxFuture<'static, Result<Raw>> {
            Box::pin(async { Err(Error::Retry("no peer".into())) })
        }

        fn blobs(&self, _: EndpointId) -> BoxFuture<'static, Result<Stream>> {
            Box::pin(async { Err(Error::Retry("no peer".into())) })
        }
    }

    /// `ssh`, keeping the principal of each session it handles.
    struct Recorder(Arc<Mutex<Vec<Principal>>>);

    impl Native for Recorder {
        const NAME: &'static str = native::SSH;
    }

    impl Handler for Recorder {
        type Request = Session;

        fn handle(
            &self,
            principal: Principal,
            _: Message<Session>,
        ) -> BoxFuture<'static, Result<Message<()>>> {
            lock(&self.0).push(principal);
            Box::pin(async { Ok(Message::from(())) })
        }
    }

    #[tokio::test]
    async fn a_peer_whose_key_is_the_locket_s_is_the_operator_and_is_admitted() {
        let root = Seed::<Root>::generate();
        let names = Names {
            locket: Name::from_static("test"),
            host: Name::from_static("one"),
        };
        let credential = Credential::new(&root, names.clone(), None);
        let locket = root.child(&names.locket);
        let ssh = schema::declaration::Component {
            source: Source::Native,
            world: native::ssh(),
            hosts: vec![names.host.clone()],
            names: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 0,
        };
        let host = Host {
            id: credential.seed().id(),
            platform: Platform::X86_64Linux,
            system: None,
            machine: None,
        };
        let declaration = Declaration {
            locket: names.locket.clone(),
            serial: 1,
            hosts: BTreeMap::from([(names.host.clone(), host)]),
            stores: Vec::new(),
            components: BTreeMap::from([(Name::from_static(native::SSH), ssh)]),
            topics: BTreeMap::new(),
        };
        let directory = tempfile::tempdir().expect("a directory");
        let directories = Directories {
            root: directory.path().join("root"),
            state: directory.path().join("state"),
        };
        let held = Arc::new(Mutex::new(None));
        let wire = Fake {
            id: EndpointId::from(credential.seed().id()),
            inbound: held.clone(),
        };
        let principals = Arc::new(Mutex::new(Vec::new()));
        let kernel = Kernel::host(credential, wire, directories)
            .handler(Recorder(principals.clone()))
            .start()
            .expect("the kernel starts");
        kernel
            .declare(Signed::sign(&declaration, &locket))
            .expect("the declaration applies");
        let inbound = lock(&held).clone().expect("the kernel listens");
        let session = || Head {
            sender: Name::from_static(native::LOCKET),
            target: Name::from_static(native::SSH),
            interface: Session::INTERFACE.to_owned(),
            function: Session::FUNCTION.to_owned(),
        };
        let message = || Message::from(schema::encode(&Session));
        let operator = EndpointId::from_bytes(locket.id().as_bytes()).expect("a public key");
        let stranger = Seed::<Root>::generate().child(&names.locket);
        let stranger = EndpointId::from(stranger.child(&names.host).id());
        let admitted = inbound.request(operator, session(), message()).await;
        assert!(admitted.is_ok(), "{admitted:?}");
        let refused = inbound.request(stranger, session(), message()).await;
        assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
        assert_eq!(*lock(&principals), [Principal::Operator]);
        assert!(inbound.member(operator) && !inbound.member(stranger));
    }
}
