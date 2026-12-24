//! A kernel's state, and its one operation: delivering a request from a caller to the component
//! that answers it, if the kernel's routes admit it.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures::stream::{self, FuturesUnordered};
use futures::{Stream, StreamExt as _};
use identity::{Credential, EndpointId, FilesKey, Format as _, Host, Id, Locket, Sealed, Seed};
use net::Body;
use parking_lot::Mutex;
use schema::database::Next;
use schema::declaration::{Declaration, Signed, Signer};
use schema::interface::http::{CLIENT as HTTP_CLIENT, HANDLER as HTTP_HANDLER};
use schema::kernel::{self, Ping, State, Status};
use schema::native;
use schema::{Caller, Error, Interface, Name, Placement, Request as _, Result, TopicName};
use tokio::sync::{Notify, watch};

use crate::clock::Clock;
use crate::component::{Components, installed};
use crate::instance::{self, Change, Jobs, Placed, Shown, Slot};
use crate::kept::Kept;
use crate::native::{Handle, Native, Natives};
use crate::refused::Refused;
use crate::routes::{self, Routes, Target};
use crate::state::Network;
use crate::stored::Stored;
use crate::wire::{self, Head, Sender};
use crate::{Builder, Directories, Message, Output, web};

type Raw = Message<Vec<u8>>;

/// The wait before a kernel that no other host answers asks them again.
const ASK: Duration = Duration::from_secs(5);

/// The state of a native component that the declaration places on the host and its program lacks.
const NATIVE: &str = "native component not loaded";

pub(crate) struct Identity(pub(crate) Credential<Host>);

impl Identity {
    pub(crate) fn host(&self) -> &Name {
        &self.0.names().host
    }

    pub(crate) fn seed(&self) -> &Seed<Host> {
        self.0.seed()
    }

    pub(crate) fn caller(&self, component: &Name) -> Caller {
        sender_on(self.host(), &Sender::Component(component.clone()))
    }

    pub(crate) fn locket(&self) -> Id<Locket> {
        self.0.locket()
    }

    pub(crate) fn locket_name(&self) -> &Name {
        &self.0.names().locket
    }
}

pub(crate) fn sender_on(host: &Name, sender: &Sender) -> Caller {
    let host = host.clone();
    match sender {
        Sender::Component(component) => Caller::Component(Placement {
            component: component.clone(),
            host,
        }),
        Sender::User(user) => Caller::User {
            user: user.clone(),
            host,
        },
    }
}

pub(crate) struct Inner {
    me: Weak<Inner>,
    pub(crate) identity: Identity,
    pub(crate) endpoint: net::Endpoint,
    pub(crate) clock: Clock,
    pub(crate) seed: [u8; 32],
    /// The number of instances the kernel has created, which sets each one's randomness apart.
    pub(crate) instances: AtomicU64,
    pub(crate) directories: Directories,
    /// What the host's components read of the database.
    kept: Kept,
    pub(crate) natives: Natives,
    /// What the host's system has, which the slots run.
    installed: watch::Sender<Arc<Components>>,
    /// The declaration that the kernel admits requests by.
    applied: watch::Sender<Option<Arc<Declaration>>>,
    stored: watch::Sender<Stored>,
    /// Locked while a declaration is compared with the applied one, stored and applied, and while the
    /// slots change to another system's components.
    declaring: Mutex<()>,
    slots: Mutex<BTreeMap<Name, Placed>>,
    /// What defines `wasi:sockets`, or `None` for the host's network.
    pub(crate) network: Option<Box<Network>>,
    pub(crate) ordered: bool,
    /// Notified at each change to what the kernel runs.
    pub(crate) changed: Arc<Notify>,
    pub(crate) output: Output,
    stopped: AtomicBool,
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner")
            .field("host", self.identity.host())
            .field("directories", &self.directories)
            .finish_non_exhaustive()
    }
}

impl Inner {
    pub(crate) async fn start(builder: Builder) -> Result<Arc<Inner>, crate::Error> {
        let Builder {
            identity,
            endpoint,
            directories,
            format,
            clock,
            seed,
            network,
            output,
            ordered,
            natives,
        } = builder;
        let own = directories.state.join(native::KERNEL.as_str());
        std::fs::create_dir_all(&own).map_err(crate::Error::State)?;
        let kept = Kept::new(own.join("read"));
        let installed = installed(&directories.root).map_err(crate::Error::Installed)?;
        let applied = watch::Sender::new(None);
        let inner = Arc::new_cyclic(|me: &Weak<Inner>| {
            let natives = natives.into_iter().map(|(name, new)| {
                let declarations = applied.subscribe();
                let state = &directories.state;
                let kernel = Handle::new(&identity, &clock, state, declarations, &name);
                (name, new(kernel))
            });
            Inner {
                me: me.clone(),
                natives: natives.collect(),
                identity,
                endpoint,
                clock,
                seed,
                instances: AtomicU64::new(0),
                kept,
                directories,
                installed: watch::Sender::new(Arc::new(installed)),
                applied,
                stored: watch::Sender::new(Stored::default()),
                declaring: Mutex::default(),
                slots: Mutex::default(),
                network,
                ordered,
                changed: Arc::default(),
                output,
                stopped: AtomicBool::new(false),
            }
        });
        match Stored::kept(inner.read_stored(), &inner.identity.locket(), format) {
            Ok(stored) => inner.apply(stored),
            Err(error) => tracing::warn!("failed to apply the stored declarations: {error}"),
        }
        Ok(inner)
    }

    /// Returns the declarations in the kernel's file, or none, with a warning, if it cannot be read
    /// or decoded.
    fn read_stored(&self) -> Vec<Signed> {
        let bytes = match std::fs::read(self.stored_file()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                tracing::warn!("failed to read the stored declaration: {error}");
                return Vec::new();
            }
        };
        schema::decode(&bytes).unwrap_or_else(|error| {
            tracing::warn!("failed to decode the stored declaration: {error}");
            Vec::new()
        })
    }

    fn stored_file(&self) -> PathBuf {
        self.directories
            .state
            .join(native::KERNEL.as_str())
            .join("declarations")
    }

    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let slots = std::mem::take(&mut *self.slots.lock());
        drop(slots);
        self.changed.notify_one();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.applied.borrow().clone()
    }

    pub(crate) fn watch_declaration(&self) -> watch::Receiver<Option<Arc<Declaration>>> {
        self.applied.subscribe()
    }

    pub(crate) fn serial(&self) -> Option<u64> {
        self.declaration().map(|declaration| declaration.serial)
    }

    /// Returns the declaration that the kernel runs, or refuses for want of one.
    pub(crate) fn declared(&self) -> Result<Arc<Declaration>, Refused> {
        self.declaration().ok_or(Refused::Undeclared)
    }

    pub(crate) fn routes(&self) -> Result<Routes, Refused> {
        self.watch_routes().now().ok_or(Refused::Undeclared)
    }

    fn watch_routes(&self) -> routes::Watch {
        routes::Watch {
            declaration: self.applied.subscribe(),
            installed: self.installed.subscribe(),
            host: self.identity.host().clone(),
        }
    }

    /// Reads the components of the host's system anew, and has the slots run them.
    pub(crate) fn reload(&self) -> io::Result<()> {
        let installed = installed(&self.directories.root)?;
        let _declaring = self.declaring.lock();
        self.installed.send_replace(Arc::new(installed));
        if let Some(declaration) = self.declaration() {
            self.run(declaration);
        }
        self.changed.notify_one();
        Ok(())
    }

    pub(crate) fn stored(&self) -> Stored {
        self.stored.borrow().clone()
    }

    pub(crate) fn watch_stored(&self) -> watch::Receiver<Stored> {
        self.stored.subscribe()
    }

    /// Stores and runs what the kernel takes of `handed`, oldest first. Returns what it stores if
    /// that is newer than what it is handed.
    pub(crate) fn declare(&self, handed: Vec<Signed>) -> Result<Vec<Signed>> {
        let newest = handed.last().map(|signed| signed.envelope.clone());
        let _declaring = self.declaring.lock();
        self.take(handed)?;
        let stored = self.stored.borrow();
        let ours = stored.newest();
        let newer = ours.is_some_and(|ours| newest.is_none_or(|newest| ours.newer(&newest)));
        Ok(if newer { stored.all() } else { Vec::new() })
    }

    /// Signs `draft`, a declaration that nobody has signed, with the host's key as `caller`, and
    /// stores and runs it.
    pub(crate) fn deploy(&self, caller: &Caller, draft: Signed) -> Result<()> {
        let signer = self.user(caller)?;
        let _declaring = self.declaring.lock();
        let stored = self.stored();
        let Signed { envelope, body } = draft;
        if let Some(newest) = stored.newest()
            && (envelope.base.as_ref() != Some(&newest.digest) || !envelope.newer(newest))
        {
            return Err(Refused::overtaken(newest).into());
        }
        let envelope = envelope.sign(Some(signer), self.identity.seed());
        Ok(self.take(vec![Signed { envelope, body }])?)
    }

    /// Stores and runs what the kernel takes of `handed`, while `declaring` is locked.
    fn take(&self, handed: Vec<Signed>) -> Result<(), Refused> {
        let taken = self.stored().take(handed, &self.identity.locket());
        if let Some(stored) = taken.map_err(Refused::Invalid)? {
            let bytes = schema::encode(&stored.all());
            if let Err(error) = save(&self.stored_file(), &bytes) {
                tracing::warn!("failed to store the declarations: {error}");
            }
            self.apply(stored);
        }
        Ok(())
    }

    /// Returns `caller` if it is a user of the kernel's own host, for whom alone the kernel
    /// vouches.
    pub(crate) fn user(&self, caller: &Caller) -> Result<Signer, Refused> {
        match caller {
            Caller::User { user, host } if self.identity.host() == host => Ok(Signer {
                user: user.clone(),
                host: host.clone(),
            }),
            _ => Err(Refused::Foreign(caller.clone())),
        }
    }

    /// Returns the key of the locket's sealed files, which the declaration shares with the kernel's
    /// host.
    pub(crate) fn files_key(&self) -> Result<FilesKey> {
        let declaration = self.declared()?;
        let declared = declaration.hosts.get(self.identity.host());
        let declared = declared.ok_or(Refused::Undeclared)?;
        let key = Sealed::decode(&declared.key);
        let key = key.and_then(|key| FilesKey::shared(self.identity.seed(), &key));
        Ok(key.map_err(Refused::FilesKey)?)
    }

    fn apply(&self, stored: Stored) {
        let applied = self.stored.borrow().envelope() == stored.envelope();
        let declaration = stored.declaration();
        self.stored.send_replace(stored);
        if let Some(declaration) = declaration.filter(|_| !applied) {
            self.run(Arc::clone(&declaration));
            self.applied.send_replace(Some(declaration));
        }
        self.changed.notify_one();
    }

    pub(crate) fn status(&self) -> Status {
        let declaration = self.declaration();
        let host = self.identity.host();
        let natives = declaration.iter().flat_map(|it| it.runs(host));
        let natives = natives
            .filter(|(name, _)| native::is(name))
            .map(|(name, _)| {
                let state = match self.natives.get(name) {
                    Some(native) => native.state().borrow().clone(),
                    None if *name == native::KERNEL => State::Running,
                    None => State::Restarting(NATIVE.to_owned()),
                };
                let version = None;
                (name.clone(), kernel::Component { version, state })
            });
        let slots = self.slots.lock();
        let placed = slots.iter().map(|(name, placed)| {
            let (serving, next) = placed.versions();
            let version = Some(next.unwrap_or(serving).version.clone());
            let state = placed.state();
            (name.clone(), kernel::Component { version, state })
        });
        Status {
            host: host.clone(),
            version: identity::VERSION.to_owned(),
            serial: declaration.as_ref().map(|declaration| declaration.serial),
            digest: (self.stored.borrow().envelope()).map(|envelope| envelope.digest.clone()),
            components: natives.chain(placed).collect(),
            addresses: self.endpoint.addresses().borrow().clone(),
        }
    }

    /// Has the slots run what the host's system has, as `declaration` admits ([`Routes::running`]).
    fn run(&self, declaration: Arc<Declaration>) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let routes = Routes {
            declaration,
            installed: self.installed.borrow().clone(),
            host: self.identity.host().clone(),
        };
        let installed = routes.running();
        let start = |name: &Name| Slot::start(&me, name, installed[name].clone());
        let mut slots = self.slots.lock();
        // Read under the lock that `stop` takes once it has set `stopped`, so no slot starts after
        // `stop` has emptied them.
        if self.is_stopped() {
            return;
        }
        let running = slots
            .iter()
            .map(|(name, placed)| (name, placed.versions()))
            .collect();
        for change in instance::changes(&installed, &running) {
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
    }

    /// Reports that the instance whose state is `shown` runs, and, if it is a replacement, has it
    /// answer `name`'s requests from now on.
    pub(crate) fn loaded(&self, name: &Name, shown: &Shown) {
        let mut slots = self.slots.lock();
        shown.set(State::Running);
        if let Some(placed) = slots.get_mut(name) {
            placed.loaded(shown);
        }
    }

    fn host_of(&self, peer: EndpointId) -> Option<Name> {
        let declaration = self.declaration()?;
        let mut hosts = declaration.hosts.iter();
        let (host, _) = hosts.find(|(_, host)| EndpointId::from(host.id) == peer)?;
        Some(host.clone())
    }

    fn holder(&self, peer: EndpointId) -> bool {
        peer == EndpointId::from(self.identity.locket())
    }

    /// Returns whether the endpoint `peer` may connect. Any may to a kernel that has no
    /// declaration, to hand it one: a declaration proves itself.
    pub(crate) fn member(&self, peer: EndpointId) -> bool {
        self.declaration().is_none() || self.host_of(peer).is_some() || self.holder(peer)
    }

    /// Handles `request` from the endpoint `peer`. Its caller is its sender on the host that the
    /// declaration lists with the peer's key, so a host vouches for its own components and users
    /// alone.
    pub(crate) async fn inbound(
        &self,
        peer: EndpointId,
        request: Head,
        message: Raw,
    ) -> Result<Raw> {
        if self.declaration().is_none() && request.target == native::KERNEL {
            return crate::own::handed(self, &request, &message);
        }
        let caller = self.caller(peer, &request.sender)?;
        self.deliver(caller, request, message).await
    }

    fn caller(&self, peer: EndpointId, sender: &Sender) -> Result<Caller, Refused> {
        match self.host_of(peer) {
            Some(host) => Ok(sender_on(&host, sender)),
            None if self.holder(peer) => Ok(Caller::Holder),
            None => Err(Refused::Stranger(peer)),
        }
    }

    /// Returns the component that answers `interface` for `caller`, and the host on which it does.
    pub(crate) fn answering<'a>(
        routes: &'a Routes,
        caller: &Caller,
        interface: &Interface,
    ) -> Result<Target<'a>, Refused> {
        let target = routes.answering(interface);
        let target = target.ok_or_else(|| Refused::Unanswered(interface.clone()))?;
        routes::admit(Some(routes), caller, target, interface)?;
        Ok(target)
    }

    /// Delivers `message` on the kernel of `host`.
    pub(crate) async fn send(&self, request: Head, host: &Name, message: Raw) -> Result<Raw> {
        if self.identity.host() == host {
            let caller = sender_on(host, &request.sender);
            return self.deliver(caller, request, message).await;
        }
        let declaration = self.declared()?;
        let listed = declaration.hosts.get(host);
        let peer = listed.ok_or_else(|| Refused::Unknown(host.clone()))?.id;
        wire::call(&self.endpoint, (host, peer.into()), request, message).await
    }

    /// Returns once another host has answered the kernel, or at once if the declaration lists no
    /// other. It asks all of them at once, and again after [`ASK`] while none answers.
    pub(crate) async fn answered(&self) -> Result<()> {
        loop {
            if self.is_stopped() {
                return Err(Refused::Stopped.into());
            }
            let declaration = self.declared()?;
            let hosts = declaration.hosts.iter();
            let others = hosts.filter(|(name, _)| self.identity.host() != *name);
            let mut asked: FuturesUnordered<_> = others
                .map(|(_, host)| self.reaches(host.id.into()))
                .collect();
            if asked.is_empty() {
                return Ok(());
            }
            while let Some(answered) = asked.next().await {
                if answered {
                    return Ok(());
                }
            }
            tokio::time::sleep(ASK).await;
        }
    }

    /// Returns whether the kernel `peer` answers this one.
    async fn reaches(&self, peer: EndpointId) -> bool {
        let kernel = Sender::Component(native::KERNEL);
        let head = self.head(kernel, native::KERNEL, Ping::INTERFACE, Ping::FUNCTION);
        wire::answers(&self.endpoint, peer, head).await
    }

    /// Has the target of `request` handle it for as long as the declaration, and the target if it is
    /// native, admit it: the call, and the body of its answer, end once a new one does not.
    async fn deliver(&self, caller: Caller, request: Head, message: Raw) -> Result<Raw> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(Refused::Stopped.into());
        }
        let (target, interface) = (request.target.clone(), request.interface.clone());
        let mut refused = Box::pin(refusal(
            self.watch_routes(),
            self.natives.get(&target).cloned(),
            caller.clone(),
            target,
            interface,
        ));
        let answer = tokio::select! {
            biased;
            refused = &mut refused => return Err(refused),
            answered = self.handle(caller, request, message) => answered?,
        };
        let refused = stream::once(refused).map(Err);
        Ok(Message {
            value: answer.value,
            body: until(answer.body, refused.boxed()).boxed(),
        })
    }

    async fn handle(&self, caller: Caller, request: Head, message: Raw) -> Result<Raw> {
        if request.target == native::KERNEL {
            return crate::own::handle(self, &caller, &request, message).await;
        }
        if let Some(native) = self.natives.get(&request.target) {
            let (interface, function) = (&request.interface, &request.function);
            return native.handle(caller, interface, function, message).await;
        }
        let jobs = self.jobs(&request.target, &request.interface)?;
        if request.interface == HTTP_HANDLER {
            return web::serve(&jobs, message).await;
        }
        jobs.export(request.interface, request.function, message)
            .await
    }

    fn jobs(&self, target: &Name, interface: &Interface) -> Result<Jobs, Refused> {
        let slots = self.slots.lock();
        let placed = slots.get(target);
        placed.map_or_else(
            || Err(Refused::Uninstalled(target.clone())),
            |placed| placed.jobs(interface),
        )
    }

    pub(crate) fn head(
        &self,
        sender: Sender,
        target: Name,
        interface: Interface,
        function: &str,
    ) -> Head {
        Head {
            serial: self.serial(),
            sender,
            target,
            interface,
            function: function.to_owned(),
        }
    }

    /// Sends `request` of `sender` to the component that answers `wasi:http/client`, `proxy`, on
    /// this kernel.
    pub(crate) async fn fetch(
        &self,
        sender: &Name,
        request: web::HttpRequest,
    ) -> Result<web::HttpResponse, wasmtime_wasi_http::Error> {
        use wasmtime_wasi_http::Error as HttpError;

        let routes = self.routes();
        let routes = routes.map_err(|_| HttpError::DestinationUnavailable)?;
        let caller = self.identity.caller(sender);
        let target = Inner::answering(&routes, &caller, &HTTP_CLIENT);
        let (target, _) = target.map_err(|_| HttpError::HttpRequestDenied)?;
        let jobs = (self.jobs(target, &HTTP_CLIENT))
            .map_err(|refused| HttpError::from(web::unreachable(&refused.into())))?;
        jobs.client(request).await
    }

    /// Returns the host to which a request for `app` goes: this kernel's, if it runs there, or the first
    /// that answers of those where it does.
    async fn serves(&self, routes: &Routes, app: &Name) -> Result<Name, Refused> {
        let chosen = routes.host(app);
        let chosen = chosen.ok_or_else(|| Refused::Unplaced(app.clone()))?;
        let declaration = &routes.declaration;
        let hosts = &declaration.components[app].hosts;
        if self.identity.host() == chosen || hosts.len() == 1 {
            return Ok(chosen.clone());
        }
        let hosts = hosts.iter();
        let hosts = hosts.filter_map(|name| Some((name, declaration.hosts.get(name)?.id)));
        let mut asked: FuturesUnordered<_> = hosts
            .map(async |(name, id)| self.reaches(id.into()).await.then_some(name))
            .collect();
        while let Some(answered) = asked.next().await {
            if let Some(name) = answered {
                return Ok(name.clone());
            }
        }
        Ok(chosen.clone())
    }

    /// Sends `request` to the `wasi:http/handler` of the app that has its hostname as the kernel itself,
    /// on the host that [serves](Inner::serves) it.
    pub(crate) async fn app(&self, request: web::HttpRequest) -> Result<web::HttpResponse> {
        let routes = self.routes()?;
        let hostname = request.uri().host().unwrap_or_default();
        let app = routes.declaration.app(hostname);
        let app = app.ok_or_else(|| Refused::Unserved(hostname.to_owned()))?;
        let host = self.serves(&routes, app).await?;
        let kernel = Sender::Component(native::KERNEL);
        let head = self.head(kernel, app.clone(), HTTP_HANDLER, "handle");
        let response = self.send(head, &host, web::message_of(request)).await?;
        web::response_of(response)
    }
}

/// Returns why `caller` may not call `interface` of `target`, which is `native` if that is one, once the
/// routes of `watch` or the native component do not admit it.
async fn refusal(
    mut watch: routes::Watch,
    native: Option<Arc<dyn Native>>,
    caller: Caller,
    target: Name,
    interface: Interface,
) -> Error {
    loop {
        let routes = watch.now();
        let to = (&target, &watch.host);
        if let Err(refused) = routes::admit(routes.as_ref(), &caller, to, &interface) {
            return refused.into();
        }
        if let Some(Err(refused)) = native.as_ref().map(|it| it.admits(&caller, &interface)) {
            return refused;
        }
        if watch.changed().await.is_err() {
            return Refused::Stopped.into();
        }
    }
}

/// Returns `body` until `refused` has an item, which is then the last.
fn until(body: Body, refused: Body) -> impl Stream<Item = Result<Bytes>> {
    stream::unfold(Some((body, refused)), async |streams| {
        let (mut body, mut refused) = streams?;
        tokio::select! {
            biased;
            Some(refused) = refused.next() => Some((refused, None)),
            chunk = body.next() => Some((chunk?, Some((body, refused)))),
        }
    })
}

/// The target of an import of a component of this kernel, chosen each time a request is sent.
pub(crate) struct Imported {
    inner: Weak<Inner>,
    sender: Name,
    interface: Interface,
}

impl Imported {
    pub(crate) fn new(inner: Weak<Inner>, sender: Name, interface: Interface) -> Imported {
        Imported {
            inner,
            sender,
            interface,
        }
    }

    pub(crate) async fn call(&self, function: &str, message: Raw) -> Result<Raw> {
        let inner = self.inner.upgrade().ok_or(Refused::Stopped)?;
        let routes = inner.routes()?;
        let caller = inner.identity.caller(&self.sender);
        let (target, host) = Inner::answering(&routes, &caller, &self.interface)?;
        let host = if *target == self.sender {
            named(&routes, target, &message)?
        } else {
            host.clone()
        };
        let sender = Sender::Component(self.sender.clone());
        let head = || {
            inner.head(
                sender.clone(),
                target.clone(),
                self.interface.clone(),
                function,
            )
        };
        if !Next::INTERFACE.serves(&self.interface) || function != Next::FUNCTION {
            return inner.send(head(), &host, message).await;
        }
        let next: Next = schema::decode(&message.value)?;
        let topic: TopicName = next.topic.parse()?;
        if !routes.declaration.owns(&caller, &topic) {
            return inner.send(head(), &host, message).await;
        }
        let ask = || inner.send(head(), &host, Raw::from(message.value.clone()));
        inner.kept.next(next, ask).await
    }
}

/// Returns the host that the first value of `message` names, on which `component` runs: that of the
/// instance which a component that imports an interface it exports calls.
fn named(routes: &Routes, component: &Name, message: &Raw) -> Result<Name, Refused> {
    let named = postcard::take_from_bytes::<String>(&message.value).ok();
    let host = named.and_then(|(host, _)| host.parse::<Name>().ok());
    let host = host.ok_or(Refused::Unnamed)?;
    match routes.runs(component, &host) {
        true => Ok(host),
        false => Err(Refused::Elsewhere {
            component: component.clone(),
            host,
        }),
    }
}

/// Writes `bytes` to `path` whole or not at all, readable only by its owner.
pub(crate) fn save(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    let mut file = atomic_write_file::AtomicWriteFile::open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.commit()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::Error;
    use schema::declaration::{Envelope, World};
    use schema::test::{CLOUD, LOCKET, SITE, root};

    use super::*;
    use crate::fixture;

    /// Returns once `site` is `state` on the host of `kernel`.
    async fn becomes(kernel: &crate::Kernel, state: State) {
        let is = async || {
            let site = |status: Status| status.components.get(&SITE).cloned();
            while site(kernel.inner.status()).is_none_or(|site| site.state != state) {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        let is = tokio::time::timeout(Duration::from_secs(60), is()).await;
        is.unwrap_or_else(|_| panic!("`site` is not {state:?}"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_version_takes_over_once_it_runs_and_its_new_exports_are_refused_until_then() {
        const EXPORT: Interface = Interface::from_static("test:x/x@1.0.0");
        let directory = tempfile::tempdir().expect("a directory");
        let directory = directory.path();
        let exports = |exports: &[Interface]| World {
            imports: Vec::new(),
            exports: exports.to_vec(),
        };
        fixture::install(directory, &SITE, "one", exports(&[]), "(component)");
        let network = net::Network::new(0);
        let kernel = fixture::host(&network, directory, CLOUD).start().await;
        let kernel = kernel.expect("the kernel starts");
        let mut declaration = Declaration::default();
        let calls = declaration.components.get_mut(&native::KERNEL);
        calls.expect("the kernel is declared").world.imports = vec![EXPORT];
        kernel
            .declare(Envelope::seal(&declaration, &root(0).child(&LOCKET)))
            .expect("the declaration applies");
        becomes(&kernel, State::Running).await;

        fixture::install(directory, &SITE, "two", exports(&[EXPORT]), "(module)");
        kernel.reload().expect("the system's components are read");
        tokio::time::sleep(Duration::from_secs(1)).await;
        let site = kernel.inner.status().components[&SITE].clone();
        assert_eq!(site.version, Some(schema::test::path("two")));
        assert_matches!(site.state, State::Replacing(Some(_)));
        let caller = kernel.inner.identity.caller(&native::KERNEL);
        let head = (kernel.inner).head(Sender::Component(native::KERNEL), SITE, EXPORT, "call");
        let answered = (kernel.inner)
            .deliver(caller, head, Raw::from(Vec::new()))
            .await;
        assert_matches!(answered, Err(Error::Retry(_)));

        fixture::install(directory, &SITE, "three", exports(&[]), "(component)");
        kernel.reload().expect("the system's components are read");
        becomes(&kernel, State::Running).await;
        let site = kernel.inner.status().components[&SITE].clone();
        assert_eq!(site.version, Some(schema::test::path("three")));
    }
}
