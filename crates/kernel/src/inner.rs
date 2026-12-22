//! [`Inner`]: a kernel's state, and the kernel's single operation: delivering a request from a
//! caller to a component's export if the declaration admits it.
//!
//! A kernel runs the components of its [`Assignment`], each acting as itself at the kernel's site
//! ([`Identity`]), and admits requests by its membership, the declaration it applies. A host's
//! kernel derives its assignment from that declaration and its host's name, and its components
//! act as themselves on the host. The operator's kernel is given the components it runs, and they
//! act as themselves at the operator's site; its own component, `kernel`, which sends
//! the command's requests, is the operator.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use identity::{Credential, EndpointId, Host, Id, Locket, RelayUrl, Seed};
use parking_lot::Mutex;
use schema::declaration::{Declaration, Signed, Signer, Source, Unopened};
use schema::interface::http::{CLIENT as HTTP_CLIENT, HANDLER as HTTP_HANDLER};
use schema::kernel::{Declared, Ended, State, Status};
use schema::native;
use schema::{
    Caller, Error, Interface, Name, OPERATOR, Placement, Request as _, Result, Site, UserName,
};
use tokio::sync::{Notify, watch};

use crate::assignment::{Assignment, At};
use crate::clock::Clock;
use crate::instance::{self, Change, Jobs, Placed, Shown, Slot};
use crate::native::{Handle, Natives};
use crate::read::Reads;
use crate::refused::{self, Refused};
use crate::state::Network;
use crate::stored::Stored;
use crate::wire::{self, Head, Sender};
use crate::{Builder, Directories, Message, Output, web};

/// A message whose value is the postcard encoding of the tuple of its values.
type Raw = Message<Vec<u8>>;

/// The wait before a kernel that no other host answers asks them again ([`Inner::answered`]).
const ASK: Duration = Duration::from_secs(5);

/// The identity of a kernel: the site its components act at, and the seeds of their keys. A
/// host's kernel uses its host's credential; the operator's kernel uses the locket's key, and the
/// seed of the operator's site derived from it.
pub(crate) enum Identity {
    /// The kernel of the host with this credential.
    Host(Credential<Host>),
    /// The operator's kernel of the locket `locket`, using the locket's key.
    Operator {
        /// The locket's name.
        locket: Name,
        /// The locket's seed: its id verifies declarations, and its endpoint key is the
        /// operator's.
        seed: Seed<Locket>,
        /// The seed of the operator's site, the locket's seed's child [`OPERATOR`], from which
        /// each of its components' seeds is derived.
        site: Seed<Host>,
        /// The locket's relay, which issues its components' tokens, if the locket has one.
        relay: Option<RelayUrl>,
    },
}

impl Identity {
    /// Returns the identity of the operator's kernel of the locket `locket`, whose seed is `seed`
    /// and whose relay is `relay`.
    pub(crate) fn operator(locket: Name, seed: Seed<Locket>, relay: Option<RelayUrl>) -> Identity {
        let site = seed.child(&OPERATOR);
        Identity::Operator {
            locket,
            seed,
            site,
            relay,
        }
    }

    /// Returns the site of the kernel's components: its host, or the operator's site.
    pub(crate) fn site(&self) -> Site {
        match self {
            Identity::Host(credential) => Site::Host(credential.names().host.clone()),
            Identity::Operator { .. } => Site::Operator,
        }
    }

    /// Returns the seed of the kernel's site, from which the seed of each of its components is
    /// derived ([`Seed::component`]), and with which the items sealed to them open.
    pub(crate) fn seed(&self) -> &Seed<Host> {
        match self {
            Identity::Host(credential) => credential.seed(),
            Identity::Operator { site, .. } => site,
        }
    }

    /// Returns the locket's relay, which issues the tokens of the kernel's components, if the
    /// locket has one.
    pub(crate) fn relay(&self) -> Option<&RelayUrl> {
        match self {
            Identity::Host(credential) => credential.relay(),
            Identity::Operator { relay, .. } => relay.as_ref(),
        }
    }

    /// Returns the caller that `component` of this kernel is ([`component_at`]).
    pub(crate) fn caller(&self, component: &Name) -> Caller {
        component_at(self.site(), component)
    }

    /// Returns the locket's id, whose key signs declarations.
    pub(crate) fn locket(&self) -> Id<Locket> {
        match self {
            Identity::Host(credential) => credential.locket(),
            Identity::Operator { seed, .. } => seed.id(),
        }
    }

    /// Returns the locket's name.
    pub(crate) fn locket_name(&self) -> &Name {
        match self {
            Identity::Host(credential) => &credential.names().locket,
            Identity::Operator { locket, .. } => locket,
        }
    }

    /// Returns the name in the kernel's status: the host's name, or the locket's name for the
    /// operator's kernel.
    pub(crate) fn name(&self) -> Name {
        self.host().unwrap_or_else(|| self.locket_name()).clone()
    }

    /// Returns the kernel's host, whose assignment the kernel derives from each declaration it
    /// applies, or `None` for the operator's kernel, which is given the components it runs.
    pub(crate) fn host(&self) -> Option<&Name> {
        match self {
            Identity::Host(credential) => Some(&credential.names().host),
            Identity::Operator { .. } => None,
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
}

/// Returns the caller that `component` is at `site`: the component there, or, for the operator's
/// kernel's own component `kernel`, which sends the command's requests, the operator.
fn component_at(site: Site, component: &Name) -> Caller {
    if site == Site::Operator && *component == native::KERNEL {
        return Caller::Operator;
    }
    Caller::Component(Placement {
        component: component.clone(),
        site,
    })
}

/// Returns the caller that `sender` is at `site`.
///
/// # Errors
///
/// Returns [`Refused::Userless`] for a user at the operator's site, which has none.
pub(crate) fn sender_at(site: Site, sender: &Sender) -> std::result::Result<Caller, Refused> {
    match (sender, site) {
        (Sender::Component(component), site) => Ok(component_at(site, component)),
        (Sender::User(user), Site::Host(host)) => Ok(Caller::User {
            user: user.clone(),
            host,
        }),
        (Sender::User(user), Site::Operator) => Err(Refused::Userless(user.clone())),
    }
}

/// A kernel's state.
pub(crate) struct Inner {
    me: Weak<Inner>,
    pub(crate) identity: Identity,
    /// The endpoint the kernel uses to reach the other kernels and to accept connections.
    pub(crate) endpoint: net::Endpoint,
    /// The directory of the release's components, if there is one.
    pub(crate) release: Option<PathBuf>,
    /// The kernel's single clock, read by its instances, its native components and its tokens.
    pub(crate) clock: Clock,
    /// The kernel's seed, from which every random value of the kernel and its components is
    /// derived.
    pub(crate) seed: [u8; 32],
    /// The number of instances the kernel has created, which sets each instance's randomness
    /// apart from every other's.
    pub(crate) instances: AtomicU64,
    pub(crate) directories: Directories,
    /// The native components, by name.
    pub(crate) natives: Natives,
    /// The connections of each user of the host whose programs have made a call.
    pub(crate) lines: Mutex<BTreeMap<UserName, Arc<net::local::Line>>>,
    /// The applied declaration, the kernel's membership: who it admits.
    applied: watch::Sender<Option<Arc<Declaration>>>,
    /// What the kernel runs, and where a call to each component is delivered.
    assignment: Mutex<Option<Arc<Assignment>>>,
    /// The declarations the kernel stores.
    stored: watch::Sender<Stored>,
    /// Locked while a declaration is compared with the applied one, stored and applied.
    declaring: Mutex<()>,
    slots: Mutex<BTreeMap<Name, Placed>>,
    /// What defines `wasi:sockets` for a component that has the network, or `None` for
    /// wasmtime-wasi, over the host's network.
    pub(crate) network: Option<Box<Network>>,
    /// What each [`Read`](crate::Read) of a component is passed to
    /// ([`Builder::reads`](crate::Builder::reads)).
    pub(crate) reads: Option<Reads>,
    /// Whether the kernel's work runs in the order its runtime polls each task
    /// ([`Builder::ordered`](crate::Builder::ordered)).
    pub(crate) ordered: bool,
    /// Notified at each change to what the kernel runs.
    pub(crate) changed: Arc<Notify>,
    /// Takes each line the components write, and why each of their instances ends.
    pub(crate) output: Output,
    /// Whether the kernel has stopped, after which it runs and delivers nothing.
    stopped: AtomicBool,
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner")
            .field("name", &self.identity.name())
            .field("directories", &self.directories)
            .finish_non_exhaustive()
    }
}

impl Inner {
    /// Starts the kernel configured by `builder`: starts its native components, applies its stored
    /// declaration, and runs the components that declaration assigns to it.
    ///
    /// # Errors
    ///
    /// Returns an error if the kernel's state directory cannot be created.
    pub(crate) async fn start(builder: Builder) -> std::result::Result<Arc<Inner>, crate::Error> {
        let Builder {
            identity,
            operator,
            endpoint,
            directories,
            release,
            clock,
            seed,
            network,
            reads,
            output,
            ordered,
            natives,
        } = builder;
        let state = &directories.state;
        std::fs::create_dir_all(state.join(native::KERNEL.as_str()))
            .map_err(crate::Error::State)?;
        let assignment = operator.map(Assignment::new);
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
                assignment: Mutex::new(assignment.map(Arc::new)),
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
                reads,
                ordered,
                changed: Arc::default(),
                output,
                stopped: AtomicBool::new(false),
            }
        });
        inner.endpoint.admit(wire::Members(Arc::downgrade(&inner)));
        match Stored::kept(inner.read_stored(), &inner.identity.locket()) {
            Ok(stored) => inner.apply(stored),
            Err(error) => tracing::warn!("failed to apply the stored declarations: {error}"),
        }
        inner.run(inner.assignment());
        Ok(inner)
    }

    /// Returns the declarations stored in the kernel's state directory, or none if it stores
    /// none. A file that cannot be read or decoded is warned of, and none are returned.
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

    /// Returns the file in which the kernel stores its declarations.
    fn stored_file(&self) -> PathBuf {
        self.directories
            .state
            .join(native::KERNEL.as_str())
            .join("declarations")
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

    /// Returns the serial of the applied declaration.
    pub(crate) fn serial(&self) -> Option<u64> {
        self.applied
            .borrow()
            .as_ref()
            .map(|declaration| declaration.serial)
    }

    /// Returns what the kernel runs.
    fn assignment(&self) -> Option<Arc<Assignment>> {
        self.assignment.lock().clone()
    }

    /// Returns the declarations the kernel stores.
    pub(crate) fn stored(&self) -> Stored {
        self.stored.borrow().clone()
    }

    /// Returns a receiver of each change to the declarations the kernel stores.
    pub(crate) fn watch_stored(&self) -> watch::Receiver<Stored> {
        self.stored.subscribe()
    }

    /// Stores and runs what the kernel takes of `handed`, oldest first ([`Stored::take`]). Returns
    /// what it stores, oldest first, if that is newer than what it is handed, and otherwise none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the newest one's signer may not sign it, or its body is not the
    /// declaration its envelope names.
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
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] unless `caller` is a user of the kernel's own host, for whom alone
    /// the kernel vouches, and the declaration was made from the newest one the kernel stores; and
    /// the errors of [`Inner::declare`].
    pub(crate) fn deploy(&self, caller: &Caller, draft: Signed) -> Result<()> {
        let signer = match caller {
            Caller::User { user, host } if self.identity.host() == Some(host) => Signer {
                user: user.clone(),
                host: host.clone(),
            },
            _ => return Err(Refused::Foreign(caller.clone()).into()),
        };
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

    /// Makes `stored` what the kernel stores, and runs the components that its declaration assigns
    /// to the kernel's host, if that is another than the one it applied before.
    fn apply(&self, stored: Stored) {
        let applied = self.stored.borrow().envelope() == stored.envelope();
        let declaration = stored.declaration();
        self.stored.send_replace(stored);
        let Some(declaration) = declaration.filter(|_| !applied) else {
            self.changed.notify_one();
            return;
        };
        // The slots match the declaration before any request is admitted by it.
        let assignment = match self.identity.host() {
            Some(host) => Some(Assignment::of(&declaration, host)),
            None => (self.assignment()).map(|assignment| assignment.under(&declaration)),
        };
        let assignment = assignment.map(Arc::new);
        self.assignment.lock().clone_from(&assignment);
        self.run(assignment);
        self.applied.send_replace(Some(declaration));
    }

    /// Writes `stored` to the kernel's state directory.
    fn save(&self, stored: &Stored) {
        let bytes = schema::encode(&stored.all());
        if let Err(error) = save(&self.stored_file(), &bytes) {
            tracing::warn!("failed to store the declarations: {error}");
        }
    }

    /// Returns the kernel's status: what it runs, and its endpoint's addresses.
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
            host: self.identity.name(),
            version: identity::VERSION.to_owned(),
            serial: declaration.map(|declaration| declaration.serial),
            components,
            addresses: self.endpoint.addresses(),
        }
    }

    /// Returns the state of the native component `name`: the kernel's own is running unless it
    /// stores a declaration whose format it cannot read, a registered one reports its own, and
    /// one that is not registered is not loaded.
    fn native_state(&self, name: &Name) -> State {
        match self.natives.get(name) {
            Some(native) => native.state().borrow().clone(),
            None if *name == native::KERNEL => match self.stored.borrow().unread() {
                Some(unread) => State::Failed(Unopened::Format(unread.format).to_string()),
                None => State::Running,
            },
            None => State::Restarting(Ended::Native),
        }
    }

    /// Runs the components of `assignment`: applies each of the [`changes`] between what the
    /// instances of its WebAssembly components are created from and what the kernel's are. A
    /// kernel that has stopped runs nothing.
    ///
    /// [`changes`]: instance::changes
    fn run(&self, assignment: Option<Arc<Assignment>>) {
        let (Some(me), Some(assignment)) = (self.me.upgrade(), assignment) else {
            return;
        };
        let declared: BTreeMap<_, _> = assignment
            .runs()
            .map(|(name, component)| (name, &component.instance))
            .filter(|(_, instance)| instance.source != Source::Native)
            .collect();
        let start = |name: &Name| {
            let instance = declared.get(name).expect("a component started is declared");
            Slot::start(&me, assignment.clone(), name, (*instance).clone())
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

    /// Returns whether the endpoint `peer` is a member: a host the declaration lists with the
    /// peer's key, or the operator, whose key is the locket's key. Any peer is one of a kernel that
    /// has no declaration, which it may hand it: a declaration proves itself.
    pub(crate) fn member(&self, peer: EndpointId) -> bool {
        self.declaration().is_none() || self.host_of(peer).is_some() || self.operator(peer)
    }

    /// Handles `request` from the endpoint `peer`, a member, and returns the response. The
    /// request's caller is its sender on the host the declaration lists with the peer's key,
    /// or, if the peer's key is the locket's key, the sender of the operator's kernel
    /// ([`Inner::caller`]). A host thus vouches for its own components and users alone.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the peer is no longer a member, and [`Error::Reject`] for a
    /// user of the operator's kernel, which has none.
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

    /// Returns the caller that `sender` is at the endpoint `peer`: on the host the declaration lists
    /// with the peer's key, or, if the peer's key is the locket's key, at the operator's site
    /// ([`sender_at`]). The only member of a kernel that has no declaration is the operator's kernel.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Stranger`] if the peer is not a member, and the errors of [`sender_at`].
    fn caller(&self, peer: EndpointId, sender: &Sender) -> std::result::Result<Caller, Refused> {
        let site = match self.host_of(peer) {
            Some(host) => Site::Host(host),
            None if self.operator(peer) => Site::Operator,
            None => return Err(Refused::Stranger(peer)),
        };
        sender_at(site, sender)
    }

    /// Returns the target of the import `interface` of `sender`, a component of this kernel, for
    /// the request `message`: the component that answers the interface, and the host it is
    /// delivered on, `None` for this kernel. A component that imports an interface it exports
    /// reaches its own instance on the host that the request's first value names.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the kernel has no assignment, or no declaration to find the
    /// component's host by, and [`Error::Reject`] if no one component answers the interface, the
    /// sender's world does not import it, or no host runs the component.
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

    /// Returns the component that answers the import `interface` of the component `sender` of
    /// `assignment`, and where a call to it is delivered.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Unanswered`] if no one component exports the interface, and
    /// [`Refused::Denied`] if the sender's world does not import it.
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

    /// Returns the host named by the first value of `message`, a request of `component` to its
    /// own instance there.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the first value is not the name of a host that runs
    /// `component`, and [`Error::Retry`] if the kernel has no declaration.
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

    /// Sends `message` as `request` from its sender, a component of this kernel or a user of its
    /// host. The request is delivered on this kernel if `host` is `None` or this kernel's host,
    /// otherwise on the kernel of `host`.
    pub(crate) async fn send(
        &self,
        request: Head,
        host: Option<&Name>,
        message: Raw,
    ) -> Result<Raw> {
        let Some(host) = host.filter(|host| self.identity.host() != Some(*host)) else {
            let caller = sender_at(self.identity.site(), &request.sender)?;
            return self.deliver(caller, request, message).await;
        };
        let declaration = self.declaration();
        let Some(peer) = self.identity.peer(declaration.as_deref(), host) else {
            return Err(match declaration {
                Some(_) => Refused::Unknown(host.clone()).into(),
                None => undeclared(),
            });
        };
        wire::call(&self.endpoint, peer, request, message).await
    }

    /// Returns once another host that the applied declaration lists has answered the kernel, or at
    /// once if it lists no other. It asks all of them at once for the declarations they store, and
    /// again after [`ASK`] while none answers.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the kernel applies no declaration, or has stopped.
    pub(crate) async fn answered(&self) -> Result<()> {
        loop {
            if self.is_stopped() {
                return Err(Refused::Stopped.into());
            }
            let declaration = self.declaration().ok_or_else(undeclared)?;
            let hosts = declaration.hosts.iter();
            let others = hosts.filter(|(name, _)| self.identity.host() != Some(*name));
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

    /// Delivers `message` from `caller` as `request` to its target on this kernel, if the
    /// declaration admits it: to the kernel's own interface, to the native component registered
    /// under the target's name, or to the export of the target's instance.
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

    /// Returns the jobs of `target`'s instance on this kernel that answers a request for
    /// `interface` ([`Placed::jobs`](instance::Placed::jobs)).
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Undeclared`] if the kernel has no assignment, [`Refused::Absent`] if
    /// the assignment does not include `target`, and [`Refused::Unready`] if it does but no
    /// instance runs it here: one is loading, an instance that exports `interface` is loading
    /// beside the one serving, or `target` is a native component that is not registered.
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

    /// Returns the target of the import `interface` of the component `sender` of this kernel: the
    /// component that answers it, wherever that component runs.
    pub(crate) fn imported(&self, sender: &Name, interface: &Interface) -> Imported {
        Imported::new(self.me.clone(), sender.clone(), interface.clone())
    }

    /// Returns the head of a request from `sender` to `function` of `interface` of `target`,
    /// with the serial of the declaration the kernel applies.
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

    /// Sends `request` from `sender`, a component of this kernel, to the component that answers
    /// `wasi:http/client`, `edge`, on this kernel, and returns its response.
    ///
    /// # Errors
    ///
    /// Returns [`HttpRequestDenied`] if no one component answers the import,
    /// [`DestinationUnavailable`] if the kernel has no assignment or the target's instance is not
    /// running, [`DestinationNotFound`] if the target does not run here, and the target's error.
    ///
    /// [`HttpRequestDenied`]: wasmtime_wasi_http::Error::HttpRequestDenied
    /// [`DestinationUnavailable`]: wasmtime_wasi_http::Error::DestinationUnavailable
    /// [`DestinationNotFound`]: wasmtime_wasi_http::Error::DestinationNotFound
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

    /// Sends `request` to the `wasi:http/handler` of the app `app` as this kernel's own component,
    /// [`native::KERNEL`], and returns the app's response: on this host if the app runs here, and
    /// otherwise on the host the declaration places it on for this one ([`Declaration::host`]).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the kernel has no declaration, [`Error::Reject`] if no host runs
    /// a component named `app` or its response is not one, and the error of its delivery.
    pub(crate) async fn app(
        &self,
        app: &Name,
        request: web::HttpRequest,
    ) -> Result<web::HttpResponse> {
        let declaration = self.declaration().ok_or_else(undeclared)?;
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

/// The target of an import of a component of this kernel: the component that answers the import
/// when a request is sent, on this kernel or another.
pub(crate) struct Imported {
    inner: Weak<Inner>,
    sender: Name,
    interface: Interface,
}

impl Imported {
    /// Returns the target of the import `interface` of the component `sender` of the kernel
    /// `inner`.
    pub(crate) fn new(inner: Weak<Inner>, sender: Name, interface: Interface) -> Imported {
        Imported {
            inner,
            sender,
            interface,
        }
    }

    /// Sends `message`, a request to `function`, to the target, and returns the response.
    ///
    /// # Errors
    ///
    /// Returns the target's error, [`Error::Retry`] if the kernel has stopped or the target is
    /// unreachable, and [`Error::Reject`] if this kernel or the target's does not admit the
    /// request.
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

/// Atomically writes `bytes`, the encoded stored declarations, to `path`, readable only by its
/// owner.
fn save(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    let mut file = atomic_write_file::AtomicWriteFile::open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.commit()
}

/// Returns the error for a request a kernel cannot deliver because it has no declaration yet.
pub(crate) fn undeclared() -> Error {
    Refused::Undeclared.into()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::declaration::Envelope;
    use schema::test::SITE;

    use super::*;
    use crate::Kernel;

    /// Starts the operator's kernel of the canonical locket in `directory`, which is given the
    /// native component `database` and registers none.
    async fn operator(directory: &tempfile::TempDir) -> Kernel {
        let components = native::components(&[], None);
        crate::fixture::operator(directory.path(), None, components)
            .start()
            .await
            .expect("the kernel starts")
    }

    #[tokio::test(start_paused = true)]
    async fn a_target_the_kernel_does_not_run_is_absent_and_a_native_one_not_registered_unready() {
        let directory = tempfile::tempdir().expect("a directory");
        let kernel = operator(&directory).await;
        let absent = kernel.inner.jobs(&SITE, &HTTP_HANDLER).map(drop);
        assert_matches!(absent, Err(Refused::Absent(target)) if target == SITE);
        let database = native::DATABASE;
        let unregistered = (kernel.inner)
            .jobs(&database, &schema::interface::database::READ)
            .map(drop);
        assert_matches!(
            unregistered,
            Err(Refused::Unready { component, state: State::Restarting(Ended::Native) })
                if component == database
        );
    }

    /// Returns the canonical declaration at `serial` with `site` on `cloud` alone, from `source`,
    /// exporting `exports`.
    fn placed(serial: u64, source: Source, exports: &[Interface]) -> Declaration {
        let mut declaration = schema::test::declaration();
        declaration.serial = serial;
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
        let locket = schema::test::root(0).child(&schema::test::LOCKET);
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
        let second = placed(2, Source::Store(unfetched), &[EXPORT]);
        kernel
            .declare(Envelope::seal(&second, &locket))
            .expect("the declaration applies");
        tokio::time::sleep(Duration::from_secs(1)).await;
        let head = (kernel.inner).head(Sender::Component(native::KERNEL), SITE, EXPORT, "call");
        let answered = (kernel.inner)
            .deliver(Caller::Operator, head, Raw::from(Vec::new()))
            .await;
        assert_matches!(answered, Err(Error::Retry(_)));
    }
}
