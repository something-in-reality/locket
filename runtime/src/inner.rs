//! [`Inner`]: a kernel's state, and the one operation it performs: delivering a request from a
//! principal to a component's export, where the declaration admits it.
//!
//! What a kernel runs is a set of components and the principal they act as ([`Identity`]): a
//! host's kernel derives the set from the declaration it applies and its host's name, and its
//! components act as themselves on the host; the operator's kernel runs the components it was
//! built with, routed among themselves and the natives, and they act as the operator.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use bytes::Bytes;
use futures::future::BoxFuture;
use identity::{Credential, EndpointId, Host, Id, Locket, Seed};
use schema::declaration::{Component, Declaration, Grants, Signed, Source};
use schema::interface::HTTP_HANDLER;
use schema::kernel::{Declare, Declared, Diagnostic, State, Status};
use schema::native::{self, Request as _};
use schema::{Error, Hash, Name, Placement, Principal, Result};
use tokio::sync::{Notify, watch};
use wasmtime::component::{Accessor, Instance};

use crate::instance::{Jobs, Slot};
use crate::link::Target;
use crate::native::Linked;
#[cfg(feature = "test-utils")]
use crate::web::Vendor;
use crate::wire::{self, Inbound};
use crate::{Builder, Clock, Directories, Function, Message, Store, Wire, proc, web};

/// A message whose value is the postcard of its values' tuple.
type Raw = Message<Vec<u8>>;

/// What is told each declaration the kernel applies, before its components run.
pub(crate) type Applies = Arc<dyn Fn(&Arc<Declaration>) + Send + Sync>;

/// Who a kernel is: a host's, or the operator's.
pub(crate) enum Identity {
    /// The kernel of the host whose credential this is.
    Host(Credential<Host>),
    /// The operator's kernel of the locket `locket`, under the locket's key.
    Operator {
        /// The locket's seed.
        seed: Seed<Locket>,
        /// The components it runs and the natives, as a declaration of no host: what its imports
        /// are routed by.
        own: Arc<Declaration>,
    },
}

impl Identity {
    /// Returns the operator's identity of the locket `locket`, running `components` beside
    /// the natives `natives`.
    pub(crate) fn operator(
        locket: Name,
        seed: Seed<Locket>,
        components: BTreeMap<Name, Component>,
        natives: impl IntoIterator<Item = (Name, schema::declaration::World, Grants)>,
    ) -> Identity {
        let mut own = Declaration {
            locket,
            serial: 0,
            hosts: BTreeMap::new(),
            stores: Vec::new(),
            edges: Vec::new(),
            components,
            topics: BTreeMap::new(),
        };
        for (name, world, grants) in natives {
            own.components.entry(name).or_insert(Component {
                source: Source::Native,
                world,
                hosts: Vec::new(),
                names: Vec::new(),
                settings: BTreeMap::new(),
                grants,
                memory: 0,
            });
        }
        Identity::Operator {
            seed,
            own: Arc::new(own),
        }
    }

    /// Returns the principal the component `component` of this kernel acts as.
    pub(crate) fn principal(&self, component: &Name) -> Principal {
        match self {
            Identity::Host(credential) => Principal::Component(Placement {
                component: component.clone(),
                host: credential.names().host.clone(),
            }),
            Identity::Operator { .. } => Principal::Operator,
        }
    }

    /// Returns the locket's id, under which a declaration is signed.
    pub(crate) fn locket(&self) -> Id<Locket> {
        match self {
            Identity::Host(credential) => credential.locket(),
            Identity::Operator { seed, .. } => seed.id(),
        }
    }

    /// Returns the name the kernel's status bears: its host's, or the locket's for the
    /// operator's.
    pub(crate) fn name(&self) -> Name {
        match self {
            Identity::Host(credential) => credential.names().host.clone(),
            Identity::Operator { own, .. } => own.locket.clone(),
        }
    }

    /// Returns the host the kernel is of; `None` for the operator's.
    pub(crate) fn host(&self) -> Option<&Name> {
        match self {
            Identity::Host(credential) => Some(&credential.names().host),
            Identity::Operator { .. } => None,
        }
    }

    /// Returns the declaration the kernel's components are placed and routed by, where it has
    /// one: the one applied on a host, its own on the operator's.
    pub(crate) fn ruling(&self, applied: Option<Arc<Declaration>>) -> Option<Arc<Declaration>> {
        match self {
            Identity::Host(_) => applied,
            Identity::Operator { own, .. } => Some(own.clone()),
        }
    }

    /// Returns the endpoint of the kernel of `host`: on a host's kernel, the key `applied` lists
    /// for it; on the operator's, the key the locket's seed derives for its name.
    pub(crate) fn peer(&self, applied: Option<&Declaration>, host: &Name) -> Option<EndpointId> {
        match self {
            Identity::Host(_) => applied?.hosts.get(host).map(|listed| listed.id.into()),
            Identity::Operator { seed, .. } => Some(seed.child(host).id().into()),
        }
    }

    /// Returns whether `component`, as the ruling declaration states it, runs on this kernel.
    pub(crate) fn runs(&self, component: &Component) -> bool {
        match self {
            Identity::Host(credential) => component.runs_on(&credential.names().host),
            Identity::Operator { .. } => true,
        }
    }

    /// Returns the host the request to `target` is delivered on: `None` for this kernel, or the
    /// host the ruling declaration chooses.
    pub(crate) fn place<'a>(&self, ruling: &'a Declaration, target: &str) -> Option<&'a Name> {
        match self {
            Identity::Host(credential) => {
                let host = &credential.names().host;
                let chosen = ruling.host(target, host)?;
                let chosen = ruling.hosts.get_key_value(chosen).map(|(name, _)| name);
                chosen.filter(|chosen| *chosen != host)
            }
            Identity::Operator { .. } => None,
        }
    }
}

/// A kernel's state.
pub(crate) struct Inner {
    me: Weak<Inner>,
    pub(crate) identity: Identity,
    /// The name its status bears.
    pub(crate) host: Name,
    wire: Arc<dyn Wire>,
    store: Option<Arc<dyn Store>>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) seed: Option<u64>,
    pub(crate) directories: Directories,
    /// The declaration applied.
    applied: watch::Sender<Option<Arc<Declaration>>>,
    /// The declaration kept, signed: the newest declared, whose serial a declaration handed after
    /// it is compared with.
    kept: Mutex<Option<(Signed, Arc<Declaration>)>>,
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
    /// Takes each line its components write to standard error, and why their instances end.
    diagnostics: Arc<dyn Fn(Diagnostic) + Send + Sync>,
    /// Takes each declaration applied, before what it places runs.
    applies: Applies,
    /// Whether the kernel has stopped: it runs and delivers nothing.
    stopped: AtomicBool,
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
    /// Starts the kernel `builder` states: listens on its wire, applies the declaration it keeps,
    /// and runs what it places here.
    ///
    /// # Errors
    ///
    /// Returns the error of the kernel's state directory that is not made.
    pub(crate) fn start(builder: Builder) -> io::Result<Arc<Inner>> {
        let Builder {
            kernel,
            identity,
            wire,
            directories,
            proc,
            clock,
            natives,
            store,
            seed,
            diagnostics,
            applies,
            #[cfg(feature = "test-utils")]
            vendors,
        } = builder;
        std::fs::create_dir_all(directories.state.join(native::KERNEL))?;
        let host = identity.name();
        let inner = Arc::new_cyclic(|me: &Weak<Inner>| {
            drop(kernel.0.inner.set(me.clone()));
            let own: [Arc<dyn Linked>; 2] = [
                Arc::new(Own(me.clone())),
                Arc::new(crate::native::Linking(proc::Runner(proc))),
            ];
            let natives = own.into_iter().chain(natives);
            Inner {
                me: me.clone(),
                identity,
                host,
                wire,
                store,
                clock,
                seed,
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
                applies,
                stopped: AtomicBool::new(false),
            }
        });
        inner.wire.listen(Inbound(Arc::downgrade(&inner)));
        if let Ok(bytes) = std::fs::read(inner.kept_file())
            && let Ok(signed) = schema::decode::<Signed>(&bytes)
            && let Err(error) = inner.declare(signed)
        {
            tracing::warn!("the declaration kept does not apply: {error}");
        }
        inner.run();
        Ok(inner)
    }

    /// Takes `line`, which the component `component` wrote to standard error or which tells why
    /// its instance ended.
    pub(crate) fn diagnostic(&self, component: &Name, line: &str) {
        (self.diagnostics)(Diagnostic {
            host: self.host.clone(),
            component: component.clone(),
            line: line.to_owned(),
        });
    }

    /// Returns the file the kernel keeps its declaration in.
    fn kept_file(&self) -> PathBuf {
        self.directories
            .state
            .join(native::KERNEL)
            .join("declaration")
    }

    /// Stops the kernel: each instance it runs ends, its requests in flight answered `retry`, and
    /// it starts and delivers nothing again.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let slots = std::mem::take(&mut *lock(&self.slots));
        drop(slots);
        self.changed.notify_one();
    }

    /// Returns the declaration applied.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.applied.borrow().clone()
    }

    /// Returns the receiver of each declaration applied.
    pub(crate) fn declarations(&self) -> watch::Receiver<Option<Arc<Declaration>>> {
        self.applied.subscribe()
    }

    /// Returns the declaration the kernel's components are placed and routed by.
    fn ruling(&self) -> Option<Arc<Declaration>> {
        self.identity.ruling(self.declaration())
    }

    /// Returns the signed declaration kept.
    pub(crate) fn kept(&self) -> Option<Signed> {
        lock(&self.kept).as_ref().map(|(signed, _)| signed.clone())
    }

    /// Applies `signed` where the locket's key signed it and its serial is above the one kept,
    /// keeps it on disk, and runs what it places here. The declaration kept, handed again,
    /// changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the locket's key did not sign a declaration, or its
    /// serial is not above the one kept.
    pub(crate) fn declare(&self, signed: Signed) -> Result<()> {
        let declaration = self.open(&signed)?;
        let _declaring = lock(&self.declaring);
        let held = lock(&self.kept).as_ref().map(|(_, held)| held.clone());
        if held.as_deref() == Some(&declaration) {
            return Ok(());
        }
        if let Some(held) = held
            && declaration.serial <= held.serial
        {
            return Err(Error::Reject(
                "the declaration's serial is not above the one held".into(),
            ));
        }
        let declaration = Arc::new(declaration);
        let bytes = schema::encode(&signed);
        let written = identity::file::write(self.kept_file(), 0o600, |file| {
            io::Write::write_all(file, &bytes)
        });
        if let Err(error) = written {
            tracing::warn!("keeping the declaration failed: {error}");
        }
        *lock(&self.kept) = Some((signed, declaration.clone()));
        (self.applies)(&declaration);
        self.applied.send_replace(Some(declaration));
        self.run();
        Ok(())
    }

    /// Returns the declaration `signed` holds, where the locket's key signed it.
    fn open(&self, signed: &Signed) -> Result<Declaration> {
        let declaration = signed.open(&self.identity.locket());
        declaration.map_err(|error| Error::Reject(format!("no declaration of the locket: {error}")))
    }

    /// Returns what the kernel runs.
    pub(crate) fn status(&self) -> Status {
        let declaration = self.declaration();
        let ruling = self.ruling();
        let slots = lock(&self.slots);
        let placed = ruling
            .iter()
            .flat_map(|ruling| &ruling.components)
            .filter(|(_, component)| self.identity.runs(component));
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

    /// Runs what the ruling declaration places here: starts each component of WebAssembly that
    /// is not running as it states, and stops each it no longer places.
    fn run(&self) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let (Some(me), Some(ruling)) = (self.me.upgrade(), self.ruling()) else {
            return;
        };
        let placed: BTreeMap<_, _> = ruling
            .components
            .iter()
            .filter(|(_, component)| self.identity.runs(component))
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
                let slot = Slot::start(&me, ruling.clone(), name, component.clone());
                slots.insert(name.clone(), slot);
            }
        }
        self.changed.notify_one();
    }

    /// Returns the host the declaration lists with the key of the endpoint `peer`.
    fn host_of(&self, peer: EndpointId) -> Option<Name> {
        let declaration = self.declaration()?;
        let mut hosts = declaration.hosts.iter();
        let (host, _) = hosts.find(|(_, host)| EndpointId::from(host.id) == peer)?;
        Some(host.clone())
    }

    /// Returns whether `peer`'s key is the locket's: the operator's endpoint.
    fn operator(&self, peer: EndpointId) -> bool {
        peer == EndpointId::from(self.identity.locket())
    }

    /// Returns whether `peer` is a member: the declaration lists its key, or its key is the
    /// locket's.
    pub(crate) fn member(&self, peer: EndpointId) -> bool {
        self.operator(peer) || self.host_of(peer).is_some()
    }

    /// Returns the endpoint of the kernel `principal` acts from: its host's, as the declaration
    /// lists its key, or the operator's.
    pub(crate) fn endpoint(&self, principal: &Principal) -> Option<EndpointId> {
        match principal {
            Principal::Component(placement) => {
                let declaration = self.declaration()?;
                let host = declaration.hosts.get(&placement.host)?;
                Some(host.id.into())
            }
            Principal::Operator => Some(self.identity.locket().into()),
            Principal::Anonymous => None,
        }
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

    /// Admits `request` from `principal`: the operator's, where the declaration admits it, where
    /// it hands the kernel a declaration, whose signature is its authority, or, on the operator's
    /// kernel, where its own declaration routes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel holds no declaration to admit it by, and
    /// [`Error::Reject`] where it is not admitted.
    fn admit(&self, principal: &Principal, request: &wire::Request) -> Result<()> {
        let (target, interface) = (request.target.as_str(), request.interface.as_str());
        let own = target == native::KERNEL
            && interface == Declare::INTERFACE
            && request.function == Declare::FUNCTION;
        let admits = |declaration: Option<Arc<Declaration>>| {
            declaration.is_some_and(|declaration| declaration.admits(principal, target, interface))
        };
        let operator = *principal == Principal::Operator;
        if own || operator || admits(self.declaration()) || admits(self.ruling()) {
            return Ok(());
        }
        if self.ruling().is_none() {
            return Err(undeclared());
        }
        Err(Error::Reject(format!(
            "{principal} may not send `{interface}` to `{target}`"
        )))
    }

    /// Returns the component the ruling declaration routes the import `interface` of `sender`
    /// to.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel holds no declaration, and [`Error::Reject`]
    /// where no one component serves the import.
    pub(crate) fn target(&self, sender: &str, interface: &str) -> Result<String> {
        let ruling = self.ruling().ok_or_else(undeclared)?;
        let target = ruling.route(sender, interface).map(str::to_owned);
        target.ok_or_else(|| Error::Reject(format!("no route for `{interface}` from `{sender}`")))
    }

    /// Returns the host a request to `target` is delivered on: `None` for this kernel.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel holds no declaration, and [`Error::Reject`]
    /// where no host runs `target`.
    fn place(&self, target: &str) -> Result<Option<Name>> {
        let ruling = self.ruling().ok_or_else(undeclared)?;
        if !ruling.components.contains_key(target) {
            return Err(Error::Reject(format!("no component `{target}`")));
        }
        let here = ruling
            .components
            .get(target)
            .is_some_and(|component| self.identity.runs(component));
        if here {
            return Ok(None);
        }
        let host = self.identity.place(&ruling, target);
        let host = host.ok_or_else(|| Error::Reject(format!("no host runs `{target}`")))?;
        Ok(Some(host.clone()))
    }

    /// Sends `message` from the component `sender` of this kernel to `function`: on this kernel
    /// where `host` is `None`, or on the kernel of `host`.
    pub(crate) async fn send(
        &self,
        sender: &str,
        function: Function<'_>,
        host: Option<&Name>,
        message: Raw,
    ) -> Result<Raw> {
        let request = wire::Request {
            sender: sender.parse()?,
            target: function.component.parse()?,
            interface: function.interface.to_owned(),
            function: function.name.to_owned(),
        };
        let Some(host) = host.filter(|host| self.identity.host() != Some(*host)) else {
            let principal = self.identity.principal(&request.sender);
            return self.deliver(principal, request, message).await;
        };
        let declaration = self.declaration();
        let Some(peer) = self.identity.peer(declaration.as_deref(), host) else {
            return Err(match declaration {
                Some(_) => Error::Reject(format!("no host `{host}`")),
                None => undeclared(),
            });
        };
        self.wire.call(peer, request, message).await
    }

    /// Delivers `message` from `principal` as `request` to its target on this kernel, where the
    /// declaration admits it: a native component's handler, or an instance's export.
    async fn deliver(
        &self,
        principal: Principal,
        request: wire::Request,
        message: Raw,
    ) -> Result<Raw> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(Error::Retry("the kernel stopped".into()));
        }
        self.admit(&principal, &request)?;
        if let Some(native) = self.natives.get(request.target.as_str()) {
            return native.handle(principal, &request, message).await;
        }
        let jobs = self.jobs(&request.target)?;
        if request.interface == HTTP_HANDLER {
            let declaration = self.declaration();
            let admits = |name: &str| {
                declaration
                    .as_ref()
                    .is_none_or(|declaration| declaration.admits_name(&principal, name))
            };
            return web::serve(&jobs, message, admits).await;
        }
        jobs.export(request.interface, request.function, message)
            .await
    }

    /// Runs `call` with the instance of `component` on this kernel, in the instance's loop.
    pub(crate) async fn instance<R, F>(&self, component: &str, call: F) -> Result<R>
    where
        R: Send + 'static,
        F: for<'a> FnOnce(
                &'a Accessor<crate::State>,
                Instance,
            ) -> BoxFuture<'a, wasmtime::Result<R>>
            + Send
            + 'static,
    {
        self.jobs(component)?.instance(call).await
    }

    /// Returns the bytes of the blob `hash` from the kernel's store.
    pub(crate) fn read(&self, hash: Hash) -> BoxFuture<'static, Result<Bytes>> {
        match &self.store {
            Some(store) => store.read(hash),
            None => Box::pin(async { Err(Error::Retry("the kernel has no blob store".into())) }),
        }
    }

    /// Returns the jobs of `target`'s instance on this kernel.
    fn jobs(&self, target: &str) -> Result<Jobs> {
        let slots = lock(&self.slots);
        let slot = slots.get(target);
        slot.map(Slot::jobs)
            .ok_or_else(|| Error::Retry(format!("`{target}` does not run here")))
    }

    /// Returns the target of the import `interface` of the component `sender` of this kernel:
    /// whichever component the ruling declaration routes it to, where that runs.
    pub(crate) fn route(&self, sender: &Name, interface: &str) -> Arc<dyn Target> {
        Arc::new(Routed {
            inner: self.me.clone(),
            sender: sender.clone(),
            interface: interface.to_owned(),
        })
    }

    /// Answers the `wasi:http` request `request` from the component `component` of this kernel,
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
        let from = self.identity.host().map_or("", Name::as_str);
        let placement = declaration
            .named(&name, from)
            .ok_or(wasmtime_wasi_http::Error::DestinationNotFound)?;
        let function = Function {
            component: placement.component.as_str(),
            interface: HTTP_HANDLER,
            name: "handle",
        };
        let host = Some(&placement.host);
        let response = self
            .send(component, function, host, web::message_of(request))
            .await;
        web::response_of(response.map_err(web::unreachable)?)
    }
}

/// The target of an import: whichever component the ruling declaration routes it to, reached
/// from a component of this kernel.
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
            let host = inner.place(&target)?;
            let function = Function {
                component: &target,
                interface: &interface,
                name: &function,
            };
            inner.send(&sender, function, host.as_ref(), message).await
        })
    }
}

/// The native component `kernel`: it is handed declarations and asked for the one it keeps.
struct Own(Weak<Inner>);

impl Linked for Own {
    fn name(&self) -> &'static str {
        native::KERNEL
    }

    fn link(&self, _: &mut crate::Importer<'_>) -> wasmtime::Result<()> {
        Ok(())
    }

    fn handle(
        &self,
        _: Principal,
        call: &wire::Request,
        message: Raw,
    ) -> BoxFuture<'static, Result<Raw>> {
        let inner = self.0.clone();
        let function = call.function.clone();
        Box::pin(async move {
            let inner = inner
                .upgrade()
                .ok_or_else(|| Error::Retry("kernel stopped".into()))?;
            match function.as_str() {
                Declare::FUNCTION => {
                    let Declare(signed) = message.decode::<Declare>()?.value;
                    inner.declare(signed)?;
                    Message::from(()).encode()
                }
                Declared::FUNCTION => Message::from(inner.kept()).encode(),
                function => Err(Error::Reject(format!("`kernel` has no `{function}`"))),
            }
        })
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
    use identity::{Names, Root};
    use schema::declaration::{Host, Platform};
    use schema::ssh::Open;

    use super::*;
    use crate::wire::Request as Head;
    use crate::{Handler, Kernel, Native};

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
    }

    /// `ssh`, keeping the principal of each session it handles.
    struct Recorder(Arc<Mutex<Vec<Principal>>>);

    impl Native for Recorder {
        const NAME: &'static str = native::SSH;
    }

    impl Handler for Recorder {
        type Request = Open;

        fn handle(
            &self,
            principal: Principal,
            _: Message<Open>,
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
        let ssh = Component {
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
            network: BTreeMap::new(),
        };
        let declaration = Declaration {
            locket: names.locket.clone(),
            serial: 1,
            hosts: BTreeMap::from([(names.host.clone(), host)]),
            stores: Vec::new(),
            edges: Vec::new(),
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
        let open = || Head {
            sender: Name::from_static(native::KERNEL),
            target: Name::from_static(native::SSH),
            interface: Open::INTERFACE.to_owned(),
            function: Open::FUNCTION.to_owned(),
        };
        let message = || Message::from(schema::encode(&Open));
        let operator = EndpointId::from(locket.id());
        let stranger = Seed::<Root>::generate().child(&names.locket);
        let stranger = EndpointId::from(stranger.child(&names.host).id());
        let admitted = inbound.request(operator, open(), message()).await;
        assert!(admitted.is_ok(), "{admitted:?}");
        let refused = inbound.request(stranger, open(), message()).await;
        assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
        assert_eq!(*lock(&principals), [Principal::Operator]);
        assert!(inbound.member(operator) && !inbound.member(stranger));
    }
}
