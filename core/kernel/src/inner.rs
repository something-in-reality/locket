//! A kernel's state, and its one operation: delivering a request from a caller to the component
//! that answers it, if the declaration admits it.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use identity::{
    Credential, EndpointId, FilesKey, Format as _, Host, Id, Locket, RelayUrl, Sealed, Seed,
};
use parking_lot::Mutex;
use schema::declaration::{Declaration, Signed, Signer, Source, format};
use schema::interface::http::{CLIENT as HTTP_CLIENT, HANDLER as HTTP_HANDLER};
use schema::kernel::{Declared, Ended, State, Status};
use schema::native;
use schema::{Caller, Error, Interface, Name, Placement, Request as _, Result, UserName};
use tokio::sync::{Notify, watch};

use crate::assignment::{Assignment, At};
use crate::clock::Clock;
use crate::instance::{self, Change, Jobs, Placed, Shown, Slot};
use crate::native::{Handle, Natives};
use crate::refused::{self, Refused};
use crate::state::Network;
use crate::stored::Stored;
use crate::wire::{self, Head, Sender};
use crate::{Builder, Directories, Message, Output, web};

type Raw = Message<Vec<u8>>;

/// The wait before a kernel that no other host answers asks them again.
const ASK: Duration = Duration::from_secs(5);

pub(crate) struct Identity(pub(crate) Credential<Host>);

impl Identity {
    pub(crate) fn host(&self) -> &Name {
        &self.0.names().host
    }

    pub(crate) fn seed(&self) -> &Seed<Host> {
        self.0.seed()
    }

    pub(crate) fn relay(&self) -> Option<&RelayUrl> {
        self.0.relay()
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
    pub(crate) release: Option<PathBuf>,
    pub(crate) clock: Clock,
    pub(crate) seed: [u8; 32],
    /// The number of instances the kernel has created, which sets each one's randomness apart.
    pub(crate) instances: AtomicU64,
    pub(crate) directories: Directories,
    pub(crate) natives: Natives,
    pub(crate) lines: Mutex<BTreeMap<UserName, Arc<net::local::Line>>>,
    /// The declaration that the kernel runs and admits requests by.
    applied: watch::Sender<Option<Arc<Declaration>>>,
    assignment: Mutex<Option<Arc<Assignment>>>,
    stored: watch::Sender<Stored>,
    /// Locked while a declaration is compared with the applied one, stored and applied.
    declaring: Mutex<()>,
    slots: Mutex<BTreeMap<Name, Placed>>,
    /// What defines `wasi:sockets` for locket's own components, or `None` for the host's network.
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
    pub(crate) async fn start(builder: Builder) -> std::result::Result<Arc<Inner>, crate::Error> {
        let Builder {
            identity,
            endpoint,
            directories,
            release,
            clock,
            seed,
            network,
            output,
            ordered,
            natives,
        } = builder;
        let state = &directories.state;
        std::fs::create_dir_all(state.join(native::KERNEL.as_str()))
            .map_err(crate::Error::State)?;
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
                assignment: Mutex::default(),
                natives: natives.collect(),
                lines: Mutex::default(),
                identity,
                endpoint,
                release,
                clock,
                seed,
                instances: AtomicU64::new(0),
                directories,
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
        inner.endpoint.admit(wire::Members(Arc::downgrade(&inner)));
        let format = inner.release.as_deref().map_or(0, format);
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

    pub(crate) fn serial(&self) -> Option<u64> {
        self.applied
            .borrow()
            .as_ref()
            .map(|declaration| declaration.serial)
    }

    fn assignment(&self) -> Option<Arc<Assignment>> {
        self.assignment.lock().clone()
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
        let taken = self.stored().take(handed, &self.identity.locket());
        if let Some(stored) = taken.map_err(Refused::Invalid)? {
            self.save(&stored);
            self.apply(stored);
        }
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
        let taken = stored.take(vec![Signed { envelope, body }], &self.identity.locket());
        if let Some(stored) = taken.map_err(Refused::Invalid)? {
            self.save(&stored);
            self.apply(stored);
        }
        Ok(())
    }

    /// Returns `caller` if it is a user of the kernel's own host, for whom alone the kernel
    /// vouches.
    pub(crate) fn user(&self, caller: &Caller) -> std::result::Result<Signer, Refused> {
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
        let declaration = self.declaration().ok_or(Refused::Undeclared)?;
        let declared = declaration.hosts.get(self.identity.host());
        let declared = declared.ok_or(Refused::Undeclared)?;
        let key = Sealed::decode(&declared.key);
        let key = key.and_then(|key| FilesKey::shared(self.identity.seed(), &key));
        Ok(key.map_err(|error| Refused::File("the files' key".to_owned(), error))?)
    }

    fn apply(&self, stored: Stored) {
        let applied = self.stored.borrow().envelope() == stored.envelope();
        let declaration = stored.declaration();
        self.stored.send_replace(stored);
        let Some(declaration) = declaration.filter(|_| !applied) else {
            self.changed.notify_one();
            return;
        };
        // The slots match the declaration before any request is admitted by it.
        let assignment = Arc::new(Assignment::of(&declaration, self.identity.host()));
        *self.assignment.lock() = Some(Arc::clone(&assignment));
        self.run(&assignment);
        self.applied.send_replace(Some(declaration));
    }

    fn save(&self, stored: &Stored) {
        let bytes = schema::encode(&stored.all());
        if let Err(error) = save(&self.stored_file(), &bytes) {
            tracing::warn!("failed to store the declarations: {error}");
        }
    }

    pub(crate) fn status(&self) -> Status {
        let declaration = self.declaration();
        let assignment = self.assignment();
        let slots = self.slots.lock();
        let components = assignment
            .iter()
            .flat_map(|assignment| assignment.runs())
            .map(|(name, component)| {
                let state = match (&component.instance.source, slots.get(name)) {
                    (Source::Native, _) => self.native_state(name),
                    (_, Some(placed)) => placed.state(),
                    (_, None) => State::Loading,
                };
                (name.clone(), state)
            })
            .collect();
        Status {
            host: self.identity.host().clone(),
            version: identity::VERSION.to_owned(),
            serial: declaration.map(|declaration| declaration.serial),
            digest: (self.stored.borrow().envelope()).map(|envelope| envelope.digest.clone()),
            components,
            addresses: self.endpoint.addresses(),
        }
    }

    fn native_state(&self, name: &Name) -> State {
        match self.natives.get(name) {
            Some(native) => native.state().borrow().clone(),
            None if *name == native::KERNEL => State::Running,
            None => State::Restarting(Ended::Native),
        }
    }

    fn run(&self, assignment: &Arc<Assignment>) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let declared: BTreeMap<_, _> = assignment
            .runs()
            .map(|(name, component)| (name, &component.instance))
            .filter(|(_, instance)| instance.source != Source::Native)
            .collect();
        let start = |name: &Name| {
            let instance = declared.get(name).expect("a component started is declared");
            Slot::start(&me, Arc::clone(assignment), name, (*instance).clone())
        };
        let mut slots = self.slots.lock();
        // Read under the lock that `stop` takes once it has set `stopped`, so no slot starts after
        // `stop` has emptied them.
        if self.is_stopped() {
            return;
        }
        let running = slots
            .iter()
            .map(|(name, placed)| (name, placed.instances()))
            .collect();
        for change in instance::changes(&declared, &running) {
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

    fn caller(&self, peer: EndpointId, sender: &Sender) -> std::result::Result<Caller, Refused> {
        match self.host_of(peer) {
            Some(host) => Ok(sender_on(&host, sender)),
            None if self.holder(peer) => Ok(Caller::Holder),
            None => Err(Refused::Stranger(peer)),
        }
    }

    /// Returns the component that answers `interface` for `sender`, and the host it is delivered
    /// on, `None` for this kernel. A component that imports an interface it exports reaches its own
    /// instance on the host that the request's first value names.
    pub(crate) fn target(
        &self,
        sender: &Name,
        interface: &Interface,
        message: &Raw,
    ) -> Result<(Name, Option<Name>)> {
        let assignment = self.assignment().ok_or_else(undeclared)?;
        let (target, at) = self.answering(&assignment, sender, interface)?;
        if target == sender {
            return Ok((target.clone(), Some(self.peer(sender, message)?)));
        }
        let host = match at {
            At::Here => None,
            At::Host(host) => Some(host.clone()),
            At::Nowhere if self.declaration().is_none() => return Err(undeclared()),
            At::Nowhere => return Err(Refused::Unplaced(target.clone()).into()),
        };
        Ok((target.clone(), host))
    }

    fn answering<'a>(
        &self,
        assignment: &'a Assignment,
        sender: &Name,
        interface: &Interface,
    ) -> std::result::Result<(&'a Name, &'a At), Refused> {
        let answering = assignment.answering(interface);
        let (target, at) = answering.ok_or_else(|| Refused::Unanswered(interface.clone()))?;
        let admitted = assignment.admits(sender, target, interface);
        admitted.map_err(|refused| Refused::Denied {
            caller: self.identity.caller(sender),
            refused,
        })?;
        Ok((target, at))
    }

    fn peer(&self, component: &Name, message: &Raw) -> Result<Name> {
        let named = postcard::take_from_bytes::<String>(&message.value).ok();
        let host = named.and_then(|(host, _)| host.parse::<Name>().ok());
        let host = host.ok_or(Refused::Unnamed)?;
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let component_runs = declaration.components.get(component);
        if !component_runs.is_some_and(|placed| placed.runs_on(&host)) {
            let component = component.clone();
            return Err(Refused::Elsewhere { component, host }.into());
        }
        Ok(host)
    }

    /// Delivers `message` on this kernel if `host` is `None` or this kernel's host, and otherwise
    /// on the kernel of `host`.
    pub(crate) async fn send(
        &self,
        request: Head,
        host: Option<&Name>,
        message: Raw,
    ) -> Result<Raw> {
        let Some(host) = host.filter(|host| self.identity.host() != *host) else {
            let caller = sender_on(self.identity.host(), &request.sender);
            return self.deliver(caller, request, message).await;
        };
        let declaration = self.declaration().ok_or_else(undeclared)?;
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
            let declaration = self.declaration().ok_or_else(undeclared)?;
            let hosts = declaration.hosts.iter();
            let others = hosts.filter(|(name, _)| self.identity.host() != *name);
            let mut asked: FuturesUnordered<_> = others
                .map(|(_, host)| {
                    let kernel = Sender::Component(native::KERNEL);
                    let (interface, function) = (Declared::INTERFACE, Declared::FUNCTION);
                    let head = self.head(kernel, native::KERNEL, interface, function);
                    wire::answers(&self.endpoint, host.id.into(), head)
                })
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

    async fn deliver(&self, caller: Caller, request: Head, message: Raw) -> Result<Raw> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(Refused::Stopped.into());
        }
        let declaration = self.declaration();
        let (target, interface) = (&request.target, &request.interface);
        refused::admit(declaration.as_deref(), &caller, target, interface)?;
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

    fn jobs(&self, target: &Name, interface: &Interface) -> std::result::Result<Jobs, Refused> {
        let assignment = self.assignment().ok_or(Refused::Undeclared)?;
        let slots = self.slots.lock();
        if let Some(placed) = slots.get(target) {
            return placed.jobs(interface);
        }
        let component = assignment.run(target);
        let component = component.ok_or_else(|| Refused::Absent(target.clone()))?;
        let state = match component.instance.source {
            Source::Native => self.native_state(target),
            Source::Release | Source::Store(_) => State::Loading,
        };
        Err(Refused::Unready {
            component: target.clone(),
            state,
        })
    }

    pub(crate) fn imported(&self, sender: &Name, interface: &Interface) -> Imported {
        Imported::new(self.me.clone(), sender.clone(), interface.clone())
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
    ) -> std::result::Result<web::HttpResponse, wasmtime_wasi_http::Error> {
        use wasmtime_wasi_http::Error as HttpError;

        let assignment = self.assignment().ok_or(HttpError::DestinationUnavailable)?;
        let answering = self.answering(&assignment, sender, &HTTP_CLIENT);
        let (target, _) = answering.map_err(|_| HttpError::HttpRequestDenied)?;
        let jobs = (self.jobs(target, &HTTP_CLIENT))
            .map_err(|refused| HttpError::from(web::unreachable(&refused.into())))?;
        jobs.client(request).await
    }

    /// Sends `request` to the `wasi:http/handler` of `app` as the kernel itself, on the host that
    /// the declaration chooses for this one.
    pub(crate) async fn app(&self, request: web::HttpRequest) -> Result<web::HttpResponse> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let hostname = request.uri().host().unwrap_or_default();
        let app = declaration.app(hostname);
        let app = app.ok_or_else(|| Refused::Unserved(hostname.to_owned()))?;
        let host = declaration.host(app, self.identity.host()).cloned();
        let host = host.ok_or_else(|| Refused::Unplaced(app.clone()))?;
        let head = self.head(
            Sender::Component(native::KERNEL),
            app.clone(),
            HTTP_HANDLER,
            "handle",
        );
        let response = self
            .send(head, Some(&host), web::message_of(request))
            .await?;
        web::response_of(response)
    }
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
        let (target, host) = inner.target(&self.sender, &self.interface, &message)?;
        let head = inner.head(
            Sender::Component(self.sender.clone()),
            target,
            self.interface.clone(),
            function,
        );
        inner.send(head, host.as_ref(), message).await
    }
}

/// Writes `bytes` to `path` whole or not at all, readable only by its owner.
fn save(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    let mut file = atomic_write_file::AtomicWriteFile::open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.commit()
}

pub(crate) fn undeclared() -> Error {
    Refused::Undeclared.into()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::declaration::Envelope;
    use schema::test::SITE;

    use super::*;

    fn locket() -> Seed<Locket> {
        schema::test::root(0).child(&schema::test::LOCKET)
    }

    fn placed(serial: u64, source: Source, exports: &[Interface]) -> Declaration {
        let mut declaration = Declaration {
            serial,
            ..Declaration::default()
        };
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.instance.source = source;
        site.instance.world = schema::declaration::World {
            imports: Vec::new(),
            exports: exports.to_vec(),
        };
        declaration
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_for_an_export_only_a_loading_replacement_has_is_refused_for_now() {
        const EXPORT: Interface = Interface::from_static("test:x/x@1.0.0");
        let directory = tempfile::tempdir().expect("a directory");
        let release = directory.path().join("release");
        std::fs::create_dir_all(release.join(SITE.as_str())).expect("a directory");
        let wasm = release.join(SITE.as_str()).join(schema::declaration::WASM);
        std::fs::write(wasm, "(component)").expect("the component is written");
        let network = net::Network::new(0);
        let kernel = crate::fixture::host(&network, directory.path(), schema::test::CLOUD)
            .release(&release)
            .start()
            .await
            .expect("the kernel starts");
        let locket = locket();
        let first = placed(1, Source::Release, &[]);
        kernel
            .declare(Envelope::seal(&first, &locket))
            .expect("the declaration applies");
        let running = async || {
            while kernel.inner.status().components.get(&SITE) != Some(&State::Running) {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), running())
            .await
            .expect("`site` runs");
        let unfetched = schema::declaration::Built {
            path: schema::test::path("site-2"),
            derivation: schema::nix::Derivation {
                path: schema::test::path("site-2.drv"),
                platform: schema::declaration::Platform::Aarch64Linux,
            },
        };
        let mut second = placed(2, Source::Store(unfetched), &[EXPORT]);
        let calls = second.components.get_mut(&native::KERNEL);
        let calls = calls.expect("the kernel is declared");
        calls.instance.world.imports.push(EXPORT);
        kernel
            .declare(Envelope::seal(&second, &locket))
            .expect("the declaration applies");
        tokio::time::sleep(Duration::from_secs(1)).await;
        let caller = kernel.inner.identity.caller(&native::KERNEL);
        let head = (kernel.inner).head(Sender::Component(native::KERNEL), SITE, EXPORT, "call");
        let answered = (kernel.inner)
            .deliver(caller, head, Raw::from(Vec::new()))
            .await;
        assert_matches!(answered, Err(Error::Retry(_)));
    }
}
