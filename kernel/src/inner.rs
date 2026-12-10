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
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use futures::future::BoxFuture;
use identity::{Credential, EndpointId, Host, Id, Locket, Seed};
use schema::declaration::{Component, Declaration, Signed, Source};
use schema::interface::HTTP_HANDLER;
use schema::kernel::{Declare, Diagnostic, State, Status};
use schema::native::{self, Request as _};
use schema::{Error, Name, Placement, Principal, Result};
use tokio::sync::{Notify, mpsc, watch};
use wasmtime::component::{Accessor, Instance};
use wasmtime_wasi::HostWallClock;

use crate::clock::Clock;
use crate::instance::{Jobs, Placed, Shown, Slot};
use crate::link::Target;
use crate::native::Natives;
use crate::signer::{Objects, Signer};
#[cfg(feature = "test-utils")]
use crate::web::Vendor;
use crate::wire::{self, Head};
use crate::{Builder, Directories, Message, Room, web};

/// A message whose value is the postcard of its values' tuple.
type Raw = Message<Vec<u8>>;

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
    /// Returns the operator's identity of the locket `locket`, running `components` beside the
    /// natives but `ssh`, which a host alone runs.
    pub(crate) fn operator(
        locket: Name,
        seed: Seed<Locket>,
        components: BTreeMap<Name, Component>,
    ) -> Identity {
        let natives = native::components(std::iter::empty())
            .into_iter()
            .filter(|(name, _, _)| name.as_str() != native::SSH);
        let mut own = Declaration {
            locket,
            serial: 0,
            hosts: BTreeMap::new(),
            logs: Vec::new(),
            objects: Vec::new(),
            builders: Vec::new(),
            edges: Vec::new(),
            components,
            topics: BTreeMap::new(),
        };
        for (name, world, grants) in natives {
            own.components.entry(name).or_insert(Component {
                source: Source::Native,
                world,
                hosts: Vec::new(),
                hostnames: Vec::new(),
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

    /// Returns the P-256 key of the component `component` of this kernel: its seed's on a host,
    /// and the locket's on the operator's, whose components act as the operator.
    pub(crate) fn p256_key(&self, component: &Name) -> p256::ecdsa::SigningKey {
        match self {
            Identity::Host(credential) => credential.seed().component(component).p256_key(),
            Identity::Operator { seed, .. } => seed.p256_key(),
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
    /// The endpoint it reaches the other kernels on, and accepts on.
    pub(crate) endpoint: net::Endpoint,
    /// The directory of the release's components, where it has one.
    pub(crate) release: Option<PathBuf>,
    pub(crate) clock: Arc<dyn Clock>,
    /// The same clock's wall time, which tokens are issued at.
    pub(crate) wall: Arc<dyn HostWallClock + Send + Sync>,
    pub(crate) seed: Option<u64>,
    pub(crate) directories: Directories,
    pub(crate) natives: Natives,
    /// The log, as the kernel's principal reaches it.
    pub(crate) log: log::Log,
    /// The declaration applied.
    applied: watch::Sender<Option<Arc<Declaration>>>,
    /// The declaration kept, signed: the newest declared, whose serial a declaration handed after
    /// it is compared with.
    kept: Mutex<Option<(Signed, Arc<Declaration>)>>,
    /// Held while a declaration is compared with the one applied, kept and applied.
    declaring: Mutex<()>,
    slots: Mutex<BTreeMap<Name, Placed>>,
    /// The stand-ins for the vendors' hosts `wasi:http/client` reaches, where the kernel stands
    /// in for the internet.
    #[cfg(feature = "test-utils")]
    pub(crate) vendors: Option<Arc<BTreeMap<String, Vendor>>>,
    /// Notified at each change of what the kernel runs.
    pub(crate) changed: Arc<Notify>,
    /// Takes each line its components write to standard error, and why their instances end.
    diagnostics: mpsc::UnboundedSender<Diagnostic>,
    /// Whether each diagnostic is also written to this process's standard error.
    echoed: bool,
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
    /// Starts the kernel `builder` states: opens its native components, applies the
    /// declaration it keeps, and runs what it places here. Returns it, and the receiver of each
    /// diagnostic it takes.
    ///
    /// # Errors
    ///
    /// Returns the error of a native component or a state directory that is not made.
    pub(crate) async fn start(
        builder: Builder,
    ) -> std::result::Result<(Arc<Inner>, mpsc::UnboundedReceiver<Diagnostic>), crate::Error> {
        let Builder {
            identity,
            endpoint,
            directories,
            release,
            proc,
            clock,
            wall,
            room,
            seed,
            #[cfg(feature = "test-utils")]
            vendors,
            stderr,
        } = builder;
        let state = &directories.state;
        std::fs::create_dir_all(state.join(native::KERNEL)).map_err(crate::Error::State)?;
        let host = identity.host().cloned();
        let log = log::Component::new(
            host.clone(),
            state.join(native::LOG),
            endpoint.clone(),
            wall.clone(),
        );
        let room = room.unwrap_or_else(|| Room::Disk(state.join(native::OBJECT)));
        let made = Arc::new(OnceLock::new());
        let named = Name::from_static(native::OBJECT);
        let objects = Objects {
            inner: made.clone(),
            signer: Signer::of(&identity, &named, wall.clone()),
        };
        let object = object::Component::open(
            host.clone(),
            log.log(identity.principal(&named)),
            room,
            objects,
        )
        .map_err(crate::Error::Object)?;
        let ssh = match &identity {
            Identity::Host(credential) => {
                let keys = ssh::ServerKeys::new(credential.seed(), credential.locket());
                let server = ssh::Server::new(state.join(native::SSH), &keys);
                Some(server.map_err(crate::Error::Ssh)?)
            }
            Identity::Operator { .. } => None,
        };
        let own = log.log(identity.principal(&Name::from_static(native::KERNEL)));
        let natives = Natives {
            log,
            object,
            proc,
            ssh,
        };
        let (diagnostics, published) = mpsc::unbounded_channel();
        let inner = Arc::new_cyclic(|me: &Weak<Inner>| Inner {
            me: me.clone(),
            host: identity.name(),
            echoed: stderr || host.is_none(),
            identity,
            endpoint,
            release,
            clock,
            wall,
            seed,
            directories,
            natives,
            log: own,
            applied: watch::Sender::new(None),
            kept: Mutex::default(),
            declaring: Mutex::default(),
            slots: Mutex::default(),
            #[cfg(feature = "test-utils")]
            vendors: vendors.map(Arc::new),
            changed: Arc::default(),
            diagnostics,
            stopped: AtomicBool::new(false),
        });
        drop(made.set(Arc::downgrade(&inner)));
        if let Ok(bytes) = std::fs::read(inner.kept_file())
            && let Ok(signed) = schema::decode::<Signed>(&bytes)
            && let Err(error) = inner.declare(signed)
        {
            tracing::warn!("the declaration kept does not apply: {error}");
        }
        inner.run();
        Ok((inner, published))
    }

    /// Takes `line`, which the component `component` wrote to standard error or which tells why
    /// its instance ended.
    pub(crate) fn diagnostic(&self, component: &Name, line: &str) {
        let diagnostic = Diagnostic {
            host: self.host.clone(),
            component: component.clone(),
            line: line.to_owned(),
        };
        if self.echoed {
            eprintln!("{}/{component}: {line}", self.host);
        }
        drop(self.diagnostics.send(diagnostic));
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

    /// Returns whether the kernel has stopped.
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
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
        self.natives.log.apply(&declaration);
        self.natives.object.apply(&declaration);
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
                    (Source::Native, _) => State::Running,
                    (_, Some(placed)) => placed.state(),
                    (_, None) => State::Waiting("not started".into()),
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

    /// Runs what the ruling declaration places here: starts each component of WebAssembly it
    /// newly places, starts beside the serving instance each whose statement changes, and stops
    /// each it no longer places.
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
            .filter(|(_, component)| component.source != Source::Native)
            .collect();
        let mut slots = lock(&self.slots);
        slots.retain(|name, _| placed.contains_key(name));
        for (name, component) in placed {
            let start = || Slot::start(&me, ruling.clone(), name, component.clone());
            match slots.get_mut(name) {
                Some(held) => held.restate(component, start),
                None => {
                    slots.insert(name.clone(), Placed::new(start()));
                }
            }
        }
        self.changed.notify_one();
    }

    /// Shows the instance of the slot of `name` whose state `shown` holds running, and makes
    /// that slot the one that serves `name`'s requests where it is the next one.
    pub(crate) fn loaded(&self, name: &Name, shown: &Shown) {
        let mut slots = lock(&self.slots);
        shown.set(State::Running);
        if let Some(placed) = slots.get_mut(name) {
            placed.loaded(shown);
        }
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

    /// Answers `request` from the endpoint `peer`: its sender on the host the declaration lists
    /// with the peer's key, the operator where the peer's key is the locket's, or anonymous.
    pub(crate) async fn inbound(
        &self,
        peer: EndpointId,
        request: Head,
        message: Raw,
    ) -> Result<Raw> {
        let principal = self.principal(peer, &request.sender);
        self.deliver(principal, request, message).await
    }

    /// Returns who `component` of the endpoint `peer` is: the component on the host the
    /// declaration lists with the peer's key, the operator where the peer's key is the locket's,
    /// or anonymous.
    pub(crate) fn principal(&self, peer: EndpointId, component: &Name) -> Principal {
        match self.host_of(peer) {
            Some(host) => Principal::Component(Placement {
                component: component.clone(),
                host,
            }),
            None if self.operator(peer) => Principal::Operator,
            None => Principal::Anonymous,
        }
    }

    /// Admits `request` from `principal`: the operator's, where the declaration admits it, where
    /// it hands the kernel a declaration, whose signature is its authority, or, on the operator's
    /// kernel, where its own declaration routes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel holds no declaration to admit it by, and
    /// [`Error::Reject`] where it is not admitted.
    fn admit(&self, principal: &Principal, request: &Head) -> Result<()> {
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

    /// Sends `message` as `request` from its sender, a component of this kernel: on this kernel
    /// where `host` is `None` or this kernel's, or on the kernel of `host`.
    pub(crate) async fn send(
        &self,
        request: Head,
        host: Option<&Name>,
        message: Raw,
    ) -> Result<Raw> {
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
        wire::call(&self.endpoint, peer, request, message).await
    }

    /// Delivers `message` from `principal` as `request` to its target on this kernel, where the
    /// declaration admits it: a native component's handler, or an instance's export.
    async fn deliver(&self, principal: Principal, request: Head, message: Raw) -> Result<Raw> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(Error::Retry("the kernel stopped".into()));
        }
        self.admit(&principal, &request)?;
        if self.native(&request.target) {
            return crate::native::handle(self, &principal, &request, message).await;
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
                &'a Accessor<crate::state::State>,
                Instance,
            ) -> BoxFuture<'a, wasmtime::Result<R>>
            + Send
            + 'static,
    {
        self.jobs(component)?.instance(call).await
    }

    /// Returns whether `target` is a native component: one of the kernel's own, or a component
    /// the ruling declaration states native.
    fn native(&self, target: &str) -> bool {
        let own = [
            native::KERNEL,
            native::LOG,
            native::OBJECT,
            native::PROC,
            native::SSH,
        ];
        own.contains(&target)
            || self.ruling().is_some_and(|ruling| {
                let stated = ruling.components.get(target);
                stated.is_some_and(|component| component.source == Source::Native)
            })
    }

    /// Returns the jobs of `target`'s instance on this kernel.
    fn jobs(&self, target: &str) -> Result<Jobs> {
        let slots = lock(&self.slots);
        let placed = slots.get(target);
        placed
            .map(Placed::jobs)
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
        let head = Head {
            sender: component.clone(),
            target: placement.component,
            interface: HTTP_HANDLER.to_owned(),
            function: "handle".to_owned(),
        };
        let host = Some(&placement.host);
        let response = self.send(head, host, web::message_of(request)).await;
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
            let head = Head {
                sender,
                target: target.parse()?,
                interface,
                function,
            };
            inner.send(head, host.as_ref(), message).await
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
    use std::path::Path;
    use std::time::Duration;

    use identity::{Names, Root};
    use schema::declaration::{Built, Grants, Host, Platform, World};
    use schema::nix::{Derivation, StorePath};
    use wasmtime::AsContextMut as _;

    use super::*;
    use crate::Kernel;

    /// Returns a component, as text, that exports the function `name` and nothing else.
    fn exporting(name: &str) -> String {
        format!(
            r#"(component
                (core module $m (func (export "f") (result i32) i32.const 0))
                (core instance $i (instantiate $m))
                (func (export "{name}") (result u32) (canon lift (core func $i "f")))
            )"#
        )
    }

    /// Writes `wasm` as the file `component.wasm` of `directory`.
    fn write(directory: &Path, wasm: &str) {
        std::fs::create_dir_all(directory).expect("the component's directory is made");
        std::fs::write(directory.join("component.wasm"), wasm).expect("the component is written");
    }

    /// Returns whether the instance that serves `component` on `kernel` exports the function
    /// `function`.
    async fn exports(kernel: &Kernel, component: &str, function: &'static str) -> Result<bool> {
        kernel
            .inner
            .instance(component, move |accessor, instance| {
                Box::pin(async move {
                    Ok(accessor.with(|mut store| {
                        let store = store.as_context_mut();
                        instance.get_export_index(store, None, function).is_some()
                    }))
                })
            })
            .await
    }

    /// Waits until `kernel` shows `component` in a state `holds` is true of.
    async fn shown(kernel: &Kernel, component: &str, holds: impl Fn(&State) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !kernel
            .status()
            .components
            .get(component)
            .is_some_and(&holds)
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{:?}",
                kernel.status()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_component_restated_serves_from_its_old_instance_until_its_new_one_runs() {
        let root = Seed::<Root>::generate();
        let names = Names {
            locket: Name::from_static("test"),
            host: Name::from_static("one"),
        };
        let credential = Credential::new(&root, names.clone(), None);
        let locket = root.child(&names.locket);
        let app = Name::from_static("app");
        let component = Component {
            source: Source::Release,
            world: World::default(),
            hosts: vec![names.host.clone()],
            hostnames: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 16 << 20,
        };
        let host = Host {
            id: credential.seed().id(),
            platform: Platform::X86_64Linux,
            system: None,
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        };
        let mut declaration = Declaration {
            locket: names.locket.clone(),
            serial: 1,
            hosts: BTreeMap::from([(names.host.clone(), host)]),
            logs: Vec::new(),
            objects: Vec::new(),
            builders: Vec::new(),
            edges: Vec::new(),
            components: BTreeMap::from([(app.clone(), component)]),
            topics: BTreeMap::new(),
        };
        let directory = tempfile::tempdir().expect("a directory");
        let directories = Directories {
            root: directory.path().join("root"),
            state: directory.path().join("state"),
        };
        let release = directory.path().join("release");
        write(&release.join("app"), &exporting("old"));
        let path = "/nix/store/00000000000000000000000000000000-app";
        let stored = directories.root.join(path.trim_start_matches('/'));
        let endpoint = net::Network::new(0).endpoint(EndpointId::from(credential.seed().id()));
        let kernel = Kernel::host(credential, endpoint, directories)
            .release(&release)
            .room(Room::Memory)
            .start()
            .await
            .expect("the kernel starts");
        kernel
            .declare(Signed::sign(&declaration, &locket))
            .expect("the declaration applies");
        shown(&kernel, "app", |state| *state == State::Running).await;
        assert_eq!(exports(&kernel, "app", "old").await, Ok(true));

        declaration.serial = 2;
        let restated = declaration
            .components
            .get_mut(&app)
            .expect("`app` is placed");
        restated.source = Source::Store(Built {
            path: StorePath(path.into()),
            derivation: Derivation {
                path: StorePath(format!("{path}.drv")),
                platform: Platform::Aarch64Linux,
            },
        });
        kernel
            .declare(Signed::sign(&declaration, &locket))
            .expect("the declaration applies");
        let unread =
            |state: &State| matches!(state, State::Replacing(why) if why.contains("reading"));
        shown(&kernel, "app", unread).await;
        assert_eq!(exports(&kernel, "app", "old").await, Ok(true));

        write(&stored, &exporting("new"));
        shown(&kernel, "app", |state| *state == State::Running).await;
        assert_eq!(exports(&kernel, "app", "new").await, Ok(true));
        assert_eq!(exports(&kernel, "app", "old").await, Ok(false));
    }
}
