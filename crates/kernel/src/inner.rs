//! [`Inner`]: a kernel's state, and the kernel's single operation: delivering a request from a
//! principal to a component's export if the declaration admits it.
//!
//! A kernel runs a set of components, which act as a principal ([`Identity`]). A host's kernel
//! derives the set from the declaration it applies and its host's name, and its components act
//! as themselves on the host. The operator's kernel runs the components it was built with, routed
//! among themselves and the native components, and they act as the operator.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use futures::future::BoxFuture;
use identity::{Credential, EndpointId, Host, Id, Locket, Seed};
use parking_lot::Mutex;
use schema::declaration::{Component, Declaration, Signed, Source};
use schema::interface::HTTP_HANDLER;
use schema::kernel::{Diagnostic, State, Status};
use schema::native;
use schema::{Error, Name, Placement, Principal, Result};
use tokio::sync::{Notify, mpsc, watch};

use crate::clock::Clock;
use crate::instance::{self, Change, Jobs, Placed, Shown, Slot};
use crate::link::Target;
use crate::native::Natives;
use crate::signer::{Objects, Signer};
use crate::wire::{self, Head};
use crate::{Builder, Directories, Message, Room, web};

/// A message whose value is the postcard encoding of the tuple of its values.
type Raw = Message<Vec<u8>>;

/// The maximum number of diagnostics a kernel buffers while publishing them. Any further line is
/// lost and counted in the component's next diagnostic.
const DIAGNOSTICS: usize = 256;

/// The identity of a kernel: a host's kernel or the operator's kernel.
pub(crate) enum Identity {
    /// The kernel of the host with this credential.
    Host(Credential<Host>),
    /// The operator's kernel of the locket `locket`, using the locket's key.
    Operator {
        /// The locket's seed, shared by the signers of all its components.
        seed: Arc<Seed<Locket>>,
        /// The components the kernel runs and the native components, as a declaration with no
        /// hosts. The kernel routes its components' imports by this declaration.
        own: Arc<Declaration>,
    },
}

impl Identity {
    /// Returns the operator's identity for the locket `locket`, running `components` alongside
    /// every native component except `ssh`, which only a host runs.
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
            seed: Arc::new(seed),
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

    /// Returns the P-256 key of the component `component` of this kernel: derived from the
    /// component's seed on a host, and the locket's key on the operator's kernel, whose
    /// components act as the operator.
    pub(crate) fn p256_key(&self, component: &Name) -> p256::ecdsa::SigningKey {
        match self {
            Identity::Host(credential) => credential.seed().component(component).p256_key(),
            Identity::Operator { seed, .. } => seed.p256_key(),
        }
    }

    /// Returns the locket's id, whose key signs declarations.
    pub(crate) fn locket(&self) -> Id<Locket> {
        match self {
            Identity::Host(credential) => credential.locket(),
            Identity::Operator { seed, .. } => seed.id(),
        }
    }

    /// Returns the name in the kernel's status: the host's name, or the locket's name for the
    /// operator's kernel.
    pub(crate) fn name(&self) -> Name {
        match self {
            Identity::Host(credential) => credential.names().host.clone(),
            Identity::Operator { own, .. } => own.locket.clone(),
        }
    }

    /// Returns the kernel's host, or `None` for the operator's kernel.
    pub(crate) fn host(&self) -> Option<&Name> {
        match self {
            Identity::Host(credential) => Some(&credential.names().host),
            Identity::Operator { .. } => None,
        }
    }

    /// Returns the declaration that assigns and routes the kernel's components, if there is one:
    /// `applied` on a host, and the kernel's own declaration on the operator's kernel.
    pub(crate) fn ruling(&self, applied: Option<Arc<Declaration>>) -> Option<Arc<Declaration>> {
        match self {
            Identity::Host(_) => applied,
            Identity::Operator { own, .. } => Some(own.clone()),
        }
    }

    /// Returns the endpoint of the kernel of `host`. On a host's kernel, this is the key `applied`
    /// lists for `host`. On the operator's kernel, it is the key derived from the locket's seed
    /// and the host's name.
    pub(crate) fn peer(&self, applied: Option<&Declaration>, host: &Name) -> Option<EndpointId> {
        match self {
            Identity::Host(_) => applied?.hosts.get(host).map(|listed| listed.id.into()),
            Identity::Operator { seed, .. } => Some(seed.child(host).id().into()),
        }
    }

    /// Returns whether `component`, as declared by the ruling declaration, runs on this kernel.
    pub(crate) fn runs(&self, component: &Component) -> bool {
        match self {
            Identity::Host(credential) => component.runs_on(&credential.names().host),
            Identity::Operator { .. } => true,
        }
    }

    /// Returns the host on which a request to `target` is delivered: `None` for this kernel,
    /// otherwise the host chosen by the ruling declaration.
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
    /// The name in the kernel's status.
    pub(crate) host: Name,
    /// The endpoint the kernel uses to reach the other kernels and to accept connections.
    pub(crate) endpoint: net::Endpoint,
    /// The directory of the release's components, if there is one.
    pub(crate) release: Option<PathBuf>,
    /// The kernel's single clock, read by its instances, `log`, `object` and its tokens.
    pub(crate) clock: Clock,
    /// The kernel's seed, from which every random value of the kernel and its components is
    /// derived.
    pub(crate) seed: [u8; 32],
    pub(crate) directories: Directories,
    pub(crate) natives: Natives,
    /// The log, as accessed by the kernel's principal.
    pub(crate) log: log::Log,
    /// The applied declaration.
    applied: watch::Sender<Option<Arc<Declaration>>>,
    /// The stored signed declaration: the newest one received, whose serial is compared with any
    /// declaration received later.
    kept: Mutex<Option<(Signed, Arc<Declaration>)>>,
    /// Locked while a declaration is compared with the applied one, stored and applied.
    declaring: Mutex<()>,
    slots: Mutex<BTreeMap<Name, Placed>>,
    /// The sender for each request to the internet: a component's `wasi:http/client` request
    /// admitted by its grant, and `object`'s requests.
    pub(crate) internet: Arc<dyn web::Internet>,
    /// Notified at each change to what the kernel runs.
    pub(crate) changed: Arc<Notify>,
    /// Receives each line the components write to standard error, and the reason each of their
    /// instances ends, while it buffers fewer than [`DIAGNOSTICS`].
    diagnostics: mpsc::Sender<Diagnostic>,
    /// For each component, the number of lines lost since its last accepted line.
    lost: Mutex<BTreeMap<Name, u64>>,
    /// Whether each diagnostic is also written to this process's standard error.
    echoed: bool,
    /// Whether the kernel has stopped, after which it runs and delivers nothing.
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
    /// Starts the kernel configured by `builder`: opens its native components, applies its stored
    /// declaration, and runs the components that declaration assigns to it. Returns the kernel and
    /// the receiver of its diagnostics.
    ///
    /// # Errors
    ///
    /// Returns an error if a native component or a state directory cannot be created.
    pub(crate) async fn start(
        builder: Builder,
    ) -> std::result::Result<(Arc<Inner>, mpsc::Receiver<Diagnostic>), crate::Error> {
        let Builder {
            identity,
            endpoint,
            directories,
            release,
            proc,
            clock,
            room,
            seed,
            internet,
        } = builder;
        let state = &directories.state;
        std::fs::create_dir_all(state.join(native::KERNEL)).map_err(crate::Error::State)?;
        let host = identity.host().cloned();
        let log = log::Component::new(
            host.clone(),
            state.join(native::LOG),
            endpoint.clone(),
            Arc::new(clock.clone()),
            u64::from_le_bytes(seed[..8].try_into().expect("8 bytes")),
        );
        let room = room.unwrap_or_else(|| Room::Disk(state.join(native::OBJECT)));
        let made = Arc::new(OnceLock::new());
        let named = Name::from_static(native::OBJECT);
        let objects = Objects {
            inner: made.clone(),
            signer: Signer::of(&identity, &named, clock.clone()),
            internet: internet.clone(),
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
        let (diagnostics, published) = mpsc::channel(DIAGNOSTICS);
        let inner = Arc::new_cyclic(|me: &Weak<Inner>| Inner {
            me: me.clone(),
            host: identity.name(),
            echoed: host.is_none(),
            identity,
            endpoint,
            release,
            clock,
            seed,
            directories,
            natives,
            log: own,
            applied: watch::Sender::new(None),
            kept: Mutex::default(),
            declaring: Mutex::default(),
            slots: Mutex::default(),
            internet,
            changed: Arc::default(),
            diagnostics,
            lost: Mutex::default(),
            stopped: AtomicBool::new(false),
        });
        drop(made.set(Arc::downgrade(&inner)));
        inner.endpoint.admit(wire::Members(Arc::downgrade(&inner)));
        if let Ok(bytes) = std::fs::read(inner.kept_file())
            && let Ok(signed) = schema::decode::<Signed>(&bytes)
            && let Err(error) = inner.declare(signed)
        {
            tracing::warn!("failed to apply the stored declaration: {error}");
        }
        inner.run(inner.ruling());
        Ok((inner, published))
    }

    /// Records `line`, which the component `component` wrote to standard error or which describes
    /// why its instance ended, as a diagnostic that includes the number of the component's lines
    /// lost before it. If the kernel already buffers [`DIAGNOSTICS`], the line is lost and
    /// counted.
    pub(crate) fn diagnostic(&self, component: &Name, line: &str) {
        if self.echoed {
            eprintln!("{}/{component}: {line}", self.host);
        }
        let mut lost = self.lost.lock();
        let diagnostic = Diagnostic {
            component: component.clone(),
            line: line.to_owned(),
            lost: lost.remove(component).unwrap_or(0),
        };
        if let Err(mpsc::error::TrySendError::Full(diagnostic)) =
            self.diagnostics.try_send(diagnostic)
        {
            lost.insert(component.clone(), diagnostic.lost + 1);
        }
    }

    /// Returns the file in which the kernel stores its declaration.
    fn kept_file(&self) -> PathBuf {
        self.directories
            .state
            .join(native::KERNEL)
            .join("declaration")
    }

    /// Stops the kernel. Each running instance ends, its requests in flight fail with `retry`,
    /// and the kernel never starts or delivers anything again.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let slots = std::mem::take(&mut *self.slots.lock());
        drop(slots);
        self.changed.notify_one();
    }

    /// Returns whether the kernel has stopped.
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Returns the applied declaration.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.applied.borrow().clone()
    }

    /// Returns a receiver of each applied declaration.
    pub(crate) fn declarations(&self) -> watch::Receiver<Option<Arc<Declaration>>> {
        self.applied.subscribe()
    }

    /// Returns the declaration that assigns and routes the kernel's components.
    fn ruling(&self) -> Option<Arc<Declaration>> {
        self.identity.ruling(self.declaration())
    }

    /// Returns the stored signed declaration.
    pub(crate) fn kept(&self) -> Option<Signed> {
        self.kept.lock().as_ref().map(|(signed, _)| signed.clone())
    }

    /// Applies `signed` if it is signed with the locket's key and its serial is greater than the
    /// stored serial, stores it on disk, and runs the components it assigns to this kernel.
    /// Passing the stored declaration again has no effect.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if `signed` is not a declaration signed with the locket's key,
    /// or its serial is not greater than the stored serial.
    pub(crate) fn declare(&self, signed: Signed) -> Result<()> {
        let declaration = self.open(&signed)?;
        let _declaring = self.declaring.lock();
        let held = self.kept.lock().as_ref().map(|(_, held)| held.clone());
        if held.as_deref() == Some(&declaration) {
            return Ok(());
        }
        if !declaration.supersedes(held.as_ref().map(|held| held.serial)) {
            return Err(Error::Reject(
                "the declaration's serial is not above the one held".into(),
            ));
        }
        let declaration = Arc::new(declaration);
        let bytes = schema::encode(&signed);
        if let Err(error) = keep(&self.kept_file(), &bytes) {
            tracing::warn!("failed to store the declaration: {error}");
        }
        *self.kept.lock() = Some((signed, declaration.clone()));
        self.natives.log.apply(&declaration);
        self.natives.object.apply(&declaration);
        // The slots match the declaration before any request is admitted by it.
        self.run(self.identity.ruling(Some(declaration.clone())));
        self.applied.send_replace(Some(declaration));
        Ok(())
    }

    /// Returns the declaration contained in `signed`, if it is signed with the locket's key.
    fn open(&self, signed: &Signed) -> Result<Declaration> {
        let declaration = signed.open(&self.identity.locket());
        declaration.map_err(|error| Error::Reject(format!("invalid declaration: {error}")))
    }

    /// Returns the kernel's status: what it runs, and its endpoint's addresses.
    pub(crate) fn status(&self) -> Status {
        let declaration = self.declaration();
        let ruling = self.ruling();
        let slots = self.slots.lock();
        let components = ruling
            .iter()
            .flat_map(|ruling| self.placed(ruling))
            .map(|(name, component)| {
                let state = match (&component.source, slots.get(name)) {
                    (Source::Native, _) => self.natives.state(name),
                    (_, Some(placed)) => placed.state(),
                    (_, None) => State::Loading,
                };
                (name.clone(), state)
            })
            .collect();
        Status {
            host: self.host.clone(),
            version: identity::VERSION.to_owned(),
            serial: declaration.map(|declaration| declaration.serial),
            components,
            addresses: self.endpoint.addresses(),
        }
    }

    /// Returns each component that `ruling`, the ruling declaration, assigns to this kernel.
    fn placed<'a>(
        &'a self,
        ruling: &'a Declaration,
    ) -> impl Iterator<Item = (&'a Name, &'a Component)> {
        let components = ruling.components.iter();
        components.filter(|(_, component)| self.identity.runs(component))
    }

    /// Runs the components that `ruling`, the ruling declaration, assigns to this kernel: applies
    /// each of the [`changes`] between the WebAssembly components it assigns and those the kernel
    /// runs.
    ///
    /// [`changes`]: instance::changes
    fn run(&self, ruling: Option<Arc<Declaration>>) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let (Some(me), Some(ruling)) = (self.me.upgrade(), ruling) else {
            return;
        };
        let stated: BTreeMap<_, _> = self
            .placed(&ruling)
            .filter(|(_, component)| component.source != Source::Native)
            .collect();
        let start = |name: &Name| {
            let component = stated.get(name).expect("a component started is stated");
            Slot::start(&me, ruling.clone(), name, (*component).clone())
        };
        let mut slots = self.slots.lock();
        let running = slots
            .iter()
            .map(|(name, placed)| (name, placed.statements()))
            .collect();
        for change in instance::changes(&stated, &running) {
            match change {
                Change::Start(name) => {
                    let slot = start(&name);
                    slots.insert(name, Placed::new(slot));
                }
                Change::Replace(name) => {
                    let placed = slots.get_mut(&name).expect("a component replaced runs");
                    placed.replace(start(&name));
                }
                Change::Cancel(name) => {
                    let placed = slots.get_mut(&name).expect("a component cancelled runs");
                    placed.cancel();
                }
                Change::Stop(name) => drop(slots.remove(&name)),
            }
        }
        self.changed.notify_one();
    }

    /// Reports as running the instance of the slot of `name` whose state is `shown`, and, if that
    /// slot is the next slot, makes it the slot that handles `name`'s requests.
    pub(crate) fn loaded(&self, name: &Name, shown: &Shown) {
        let mut slots = self.slots.lock();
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

    /// Returns whether `peer`'s key is the locket's key, which identifies the operator's
    /// endpoint.
    fn operator(&self, peer: EndpointId) -> bool {
        peer == EndpointId::from(self.identity.locket())
    }

    /// Handles `request` from the endpoint `peer`, a member, and returns the response. The
    /// request's principal is its sender on the host the declaration lists with the peer's key,
    /// or the operator if the peer's key is the locket's key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the peer is no longer a member.
    pub(crate) async fn inbound(
        &self,
        peer: EndpointId,
        request: Head,
        message: Raw,
    ) -> Result<Raw> {
        let principal = self.principal(peer, &request.sender);
        let principal =
            principal.ok_or_else(|| Error::Retry(format!("`{peer}` is not a member")))?;
        self.deliver(principal, request, message).await
    }

    /// Returns the principal of `component` at the endpoint `peer`, if the peer is a member: the
    /// component on the host the declaration lists with the peer's key, or the operator if the
    /// peer's key is the locket's key. The only member of a kernel that has no declaration is the
    /// operator.
    pub(crate) fn principal(&self, peer: EndpointId, component: &Name) -> Option<Principal> {
        match self.host_of(peer) {
            Some(host) => Some(Principal::Component(Placement {
                component: component.clone(),
                host,
            })),
            None => self.operator(peer).then_some(Principal::Operator),
        }
    }

    /// Admits `request` from `principal` if the principal is the operator, if the applied
    /// declaration admits it, or, on the operator's kernel, if the kernel's own declaration
    /// routes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the kernel has no declaration to admit the request by, and
    /// [`Error::Reject`] if the request is not admitted.
    fn admit(&self, principal: &Principal, request: &Head) -> Result<()> {
        let (target, interface) = (request.target.as_str(), request.interface.as_str());
        let admits = |declaration: Option<Arc<Declaration>>| {
            declaration.is_some_and(|declaration| declaration.admits(principal, target, interface))
        };
        let operator = *principal == Principal::Operator;
        if operator || admits(self.declaration()) || admits(self.ruling()) {
            return Ok(());
        }
        if self.ruling().is_none() {
            return Err(undeclared());
        }
        Err(Error::Reject(format!(
            "permission denied: {principal} cannot send `{interface}` to `{target}`"
        )))
    }

    /// Returns the component to which the ruling declaration routes the import `interface` of
    /// `sender`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the kernel has no declaration, and [`Error::Reject`] if no
    /// single component serves the import.
    pub(crate) fn target(&self, sender: &str, interface: &str) -> Result<String> {
        let ruling = self.ruling().ok_or_else(undeclared)?;
        let target = ruling.route(sender, interface).map(str::to_owned);
        target.ok_or_else(|| Error::Reject(format!("no route for `{interface}` from `{sender}`")))
    }

    /// Returns the host on which a request to `target` is delivered, or `None` for this kernel.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the kernel has no declaration, and [`Error::Reject`] if no
    /// host runs `target`.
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

    /// Sends `message` as `request` from its sender, a component of this kernel. The request is
    /// delivered on this kernel if `host` is `None` or this kernel's host, otherwise on the kernel
    /// of `host`.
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

    /// Delivers `message` from `principal` as `request` to its target on this kernel, a native
    /// component's handler or an instance's export, if the declaration admits it.
    async fn deliver(&self, principal: Principal, request: Head, message: Raw) -> Result<Raw> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(Error::Retry("kernel stopped".into()));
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

    /// Returns whether `target` is a native component: one of the kernel's own, or a component
    /// the ruling declaration declares as native.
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
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the kernel has no declaration, and [`Error::Reject`] if the
    /// ruling declaration does not assign `target` to this kernel.
    fn jobs(&self, target: &str) -> Result<Jobs> {
        self.ruling().ok_or_else(undeclared)?;
        let slots = self.slots.lock();
        let placed = slots.get(target);
        placed
            .map(Placed::jobs)
            .ok_or_else(|| Error::Reject(format!("`{target}` does not run here")))
    }

    /// Returns the target of the import `interface` of the component `sender` of this kernel:
    /// the component to which the ruling declaration routes it, wherever that component runs.
    pub(crate) fn route(&self, sender: &Name, interface: &str) -> Arc<dyn Target> {
        Arc::new(Routed {
            inner: self.me.clone(),
            sender: sender.clone(),
            interface: interface.to_owned(),
        })
    }

    /// Sends the `wasi:http` request `request` from the component `component` of this kernel to
    /// the component that serves the name in its authority, and returns the response.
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

/// The target of an import of a component of this kernel: the component to which the ruling
/// declaration routes the import.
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

/// Atomically writes `bytes`, the encoded signed declaration, to `path`, readable only by its
/// owner.
fn keep(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    let mut file = atomic_write_file::AtomicWriteFile::open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.commit()
}

/// Returns the error for a request a kernel cannot route because it has no declaration yet.
fn undeclared() -> Error {
    Error::Retry("no declaration".into())
}
