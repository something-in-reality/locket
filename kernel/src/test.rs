//! The test locket: kernels in one process, joined by a wire in memory or by iroh on loopback,
//! running fake programs.
//!
//! [`Locket`] builds hosts from one seed: their keys, the locket's key that signs the
//! declaration, and the randomness of the wire and of each component all derive from it. Each
//! host reads the locket's components of WebAssembly from a release: from its blob store where
//! the test gives one ([`Builder::blob`]), and from the release in memory otherwise. Each host
//! but an undeclared one is handed the signed declaration. [`Network`] states what the wire in
//! memory models.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use identity::{Credential, EndpointId, Locket as Level, Names, Root, Seed};
use iroh::address_lookup::memory::MemoryLookup;
use locket::blob::Object;
use locket::declaration::{Component, Declaration, Grants, Host, Platform, Signed, Source, World};
use locket::interface::HTTP_HANDLER;
use locket::kernel::State;
use locket::{Error, Hash, Keep, Name, Result, Topic, native};
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::sync::watch;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::inner::lock;
use crate::proc::{Command, Process};
pub use crate::web::Vendor;
use crate::wire::{Inbound, Iroh, Request, Stream};
use crate::{
    Clock, Directories, Handler, Kernel, Message, Native, Pipe, Proc, Running, Store, Wire, runtime,
};

/// A message whose value is the postcard of its values' tuple.
type Raw = Message<Vec<u8>>;

/// The time the test locket's clocks begin at: 2026-01-01T00:00:00Z.
pub const EPOCH: Duration = Duration::from_secs(1_767_225_600);

/// The memory a component of the test locket holds, unless a test edits it: 256 MiB.
pub const MEMORY: u64 = 256 << 20;

/// The test locket's name.
pub const NAME: Name = Name::from_static("test");

/// The bytes a stream of iroh-blobs' protocol holds in flight each way on the network.
const STREAM: usize = 1 << 16;

/// The wire in memory between the kernels of one process.
///
/// It models what a test of a locket depends on, and nothing else:
///
/// - Each request and stream is delivered to the kernel of its endpoint, after a delay drawn from
///   [`Network::delay`], unless it is dropped: with probability [`Network::loss`], or where the
///   two endpoints are partitioned.
/// - A partition ([`Network::partition`]) ends what is in flight between the two endpoints, as a
///   real partition does once the connection's idle timeout passes: a request awaiting its
///   response gets [`Error::Retry`] while the handler that took it runs on; a response is not
///   delivered; a request's or a response's stream ends with [`Error::Retry`]; a stream of
///   iroh-blobs' protocol fails.
/// - It counts the bytes of the streams it carries ([`Network::carried`]).
/// - The randomness of the drops and the delays derives from the network's seed.
///
/// It models no bandwidth, no reordering within a stream, and no connection set-up.
#[derive(Clone)]
pub struct Network(Arc<Shared>);

/// What the clones of a [`Network`] share.
struct Shared {
    links: Mutex<Links>,
    /// The bytes carried by the streams of requests, and of responses.
    carried: [watch::Sender<u64>; 2],
}

/// The state of a [`Network`].
struct Links {
    random: StdRng,
    kernels: HashMap<EndpointId, Inbound>,
    /// The pairs of endpoints that reach each other not, in both orders.
    partitions: HashSet<(EndpointId, EndpointId)>,
    /// The token of each pair of endpoints, lower first, that a partition cancels: what is in
    /// flight between them holds it.
    cuts: HashMap<(EndpointId, EndpointId), CancellationToken>,
    /// The probability that a request is dropped.
    loss: f64,
    /// The range a request's delay is drawn from.
    delay: Range<Duration>,
}

impl fmt::Debug for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let links = lock(&self.0.links);
        f.debug_struct("Network")
            .field("partitions", &links.partitions)
            .field("loss", &links.loss)
            .field("delay", &links.delay)
            .finish_non_exhaustive()
    }
}

/// Returns the pair of `a` and `b`, lower first.
fn pair(a: EndpointId, b: EndpointId) -> (EndpointId, EndpointId) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Returns the error of a peer the network does not reach.
fn unreachable(peer: EndpointId) -> Error {
    Error::Retry(format!("`{peer}` is unreachable"))
}

impl Network {
    /// Returns a network that delivers everything at once, its randomness from `seed`.
    pub fn new(seed: u64) -> Network {
        let links = Links {
            random: StdRng::seed_from_u64(seed),
            kernels: HashMap::new(),
            partitions: HashSet::new(),
            cuts: HashMap::new(),
            loss: 0.0,
            delay: Duration::ZERO..Duration::ZERO,
        };
        Network(Arc::new(Shared {
            links: Mutex::new(links),
            carried: [watch::Sender::new(0), watch::Sender::new(0)],
        }))
    }

    /// Returns the wire of the endpoint `id`.
    pub fn wire(&self, id: EndpointId) -> Memory {
        Memory {
            id,
            network: self.clone(),
        }
    }

    /// Partitions `a` from `b`: each request and stream between them is dropped, and what is in
    /// flight between them ends.
    pub fn partition(&self, a: EndpointId, b: EndpointId) {
        let mut links = lock(&self.0.links);
        links.partitions.insert((a, b));
        links.partitions.insert((b, a));
        if let Some(cut) = links.cuts.remove(&pair(a, b)) {
            cut.cancel();
        }
    }

    /// Heals the partition between `a` and `b`.
    pub fn heal(&self, a: EndpointId, b: EndpointId) {
        let mut links = lock(&self.0.links);
        links.partitions.remove(&(a, b));
        links.partitions.remove(&(b, a));
    }

    /// Drops each request and stream with probability `loss`.
    pub fn loss(&self, loss: f64) {
        lock(&self.0.links).loss = loss;
    }

    /// Delays each request and stream by a duration drawn from `delay`.
    pub fn delay(&self, delay: Range<Duration>) {
        lock(&self.0.links).delay = delay;
    }

    /// Waits until the streams of the requests it carried have carried `requests` bytes, and
    /// those of the responses `responses`.
    ///
    /// # Panics
    ///
    /// Panics where the network is dropped first, which it is not while this borrows it.
    pub async fn carried(&self, requests: u64, responses: u64) {
        for (carried, bytes) in self.0.carried.iter().zip([requests, responses]) {
            let mut carried = carried.subscribe();
            let reached = carried.wait_for(|carried| *carried >= bytes).await;
            reached.expect("the network holds its counts");
        }
    }

    /// Returns whether `a` and `b` are partitioned.
    fn partitioned(&self, a: EndpointId, b: EndpointId) -> bool {
        lock(&self.0.links).partitions.contains(&(a, b))
    }

    /// Returns the kernel of `to` once what `from` sends it arrives, and the token a partition
    /// between them cancels.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the network drops it.
    async fn reach(
        &self,
        from: EndpointId,
        to: EndpointId,
    ) -> Result<(Inbound, CancellationToken)> {
        let (inbound, cut, delay) = {
            let mut links = lock(&self.0.links);
            let loss = links.loss;
            if links.partitions.contains(&(from, to)) || links.random.random_bool(loss) {
                return Err(unreachable(to));
            }
            let delay = if links.delay.is_empty() {
                links.delay.start
            } else {
                let range = links.delay.clone();
                links.random.random_range(range)
            };
            let inbound = links.kernels.get(&to).cloned();
            let inbound = inbound.ok_or_else(|| unreachable(to))?;
            let cut = links.cuts.entry(pair(from, to)).or_default().clone();
            (inbound, cut, delay)
        };
        tokio::select! {
            () = tokio::time::sleep(delay) => Ok((inbound, cut)),
            () = cut.cancelled() => Err(unreachable(to)),
        }
    }

    /// Returns what `answer` answers, where `from` and `to` are not partitioned before it does
    /// or when it is delivered. `answer` runs on while the partition holds.
    async fn answer<T: Send + 'static>(
        &self,
        from: EndpointId,
        to: EndpointId,
        cut: CancellationToken,
        answer: impl Future<Output = T> + Send + 'static,
    ) -> Result<T> {
        let answer = tokio::spawn(answer);
        let answered = tokio::select! {
            answered = answer => answered.map_err(|_| unreachable(to))?,
            () = cut.cancelled() => return Err(unreachable(to)),
        };
        if self.partitioned(from, to) {
            return Err(unreachable(to));
        }
        Ok(answered)
    }

    /// Returns `message`, each of whose streams ends with [`Error::Retry`] once `cut` is
    /// cancelled and counts what it carries on the side `side`: 0 for a request, 1 for a
    /// response.
    fn carry(&self, message: Raw, cut: &CancellationToken, side: usize) -> Raw {
        let streams = message.streams.into_iter().map(|pipe| {
            let (shared, cut) = (self.0.clone(), cut.clone());
            let counted = pipe.inspect(move |chunk| {
                if let Ok(chunk) = chunk {
                    shared.carried[side].send_modify(|carried| *carried += chunk.len() as u64);
                }
            });
            let pipe: Pipe = Box::pin(futures::stream::unfold(
                Some((counted, cut)),
                |state| async move {
                    let (mut pipe, cut) = state?;
                    let partitioned = || Some((Err(Error::Retry("partitioned".into())), None));
                    if cut.is_cancelled() {
                        return partitioned();
                    }
                    tokio::select! {
                        chunk = pipe.next() => chunk.map(|chunk| (chunk, Some((pipe, cut)))),
                        () = cut.cancelled() => partitioned(),
                    }
                },
            ));
            pipe
        });
        Message {
            value: message.value,
            streams: streams.collect(),
        }
    }
}

/// An endpoint's wire on a [`Network`].
#[derive(Debug, Clone)]
pub struct Memory {
    id: EndpointId,
    network: Network,
}

impl Wire for Memory {
    fn id(&self) -> EndpointId {
        self.id
    }

    fn listen(&self, inbound: Inbound) {
        lock(&self.network.0.links).kernels.insert(self.id, inbound);
    }

    fn call(
        &self,
        peer: EndpointId,
        request: Request,
        message: Raw,
    ) -> BoxFuture<'static, Result<Raw>> {
        let (network, from) = (self.network.clone(), self.id);
        Box::pin(async move {
            let (inbound, cut) = network.reach(from, peer).await?;
            let message = network.carry(message, &cut, 0);
            let answer = async move { inbound.request(from, request, message).await };
            let response = network.answer(from, peer, cut.clone(), answer).await??;
            Ok(network.carry(response, &cut, 1))
        })
    }

    fn blobs(&self, peer: EndpointId) -> BoxFuture<'static, Result<Stream>> {
        let (network, from) = (self.network.clone(), self.id);
        Box::pin(async move {
            let (inbound, cut) = network.reach(from, peer).await?;
            let (opened, accepted) = Stream::pair(STREAM);
            let accepted = cut_stream(accepted, &cut);
            tokio::spawn(async move { inbound.blobs(from, accepted).await });
            Ok(cut_stream(opened, &cut))
        })
    }
}

/// Returns `stream`, whose reads and writes fail once `cut` is cancelled.
fn cut_stream(stream: Stream, cut: &CancellationToken) -> Stream {
    Stream {
        send: Box::pin(Cut::new(stream.send, cut)),
        recv: Box::pin(Cut::new(stream.recv, cut)),
    }
}

/// A half of a stream that fails once its token is cancelled.
struct Cut<T: ?Sized> {
    inner: Pin<Box<T>>,
    cut: Pin<Box<WaitForCancellationFutureOwned>>,
}

impl<T: ?Sized> Cut<T> {
    fn new(inner: Pin<Box<T>>, cut: &CancellationToken) -> Cut<T> {
        Cut {
            inner,
            cut: Box::pin(cut.clone().cancelled_owned()),
        }
    }

    /// Returns the error of a stream cut, once it is.
    fn poll_cut(&mut self, cx: &mut Context<'_>) -> Option<io::Error> {
        self.cut
            .as_mut()
            .poll(cx)
            .is_ready()
            .then(|| io::Error::new(io::ErrorKind::ConnectionAborted, "partitioned"))
    }
}

impl<T: AsyncRead + ?Sized> AsyncRead for Cut<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(error) = self.poll_cut(cx) {
            return Poll::Ready(Err(error));
        }
        self.inner.as_mut().poll_read(cx, buffer)
    }
}

impl<T: AsyncWrite + ?Sized> AsyncWrite for Cut<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(error) = self.poll_cut(cx) {
            return Poll::Ready(Err(error));
        }
        self.inner.as_mut().poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(error) = self.poll_cut(cx) {
            return Poll::Ready(Err(error));
        }
        self.inner.as_mut().poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(error) = self.poll_cut(cx) {
            return Poll::Ready(Err(error));
        }
        self.inner.as_mut().poll_shutdown(cx)
    }
}

/// A clock of tokio's time, paused in a test: the wall clock begins at `epoch`.
#[derive(Debug, Clone, Copy)]
pub struct Paused {
    epoch: Duration,
    start: tokio::time::Instant,
}

impl Paused {
    /// Returns the clock, its wall clock at `epoch` since the Unix epoch now.
    pub fn new(epoch: Duration) -> Paused {
        Paused {
            epoch,
            start: tokio::time::Instant::now(),
        }
    }
}

impl Clock for Paused {
    fn now(&self) -> Duration {
        self.epoch + self.start.elapsed()
    }

    fn monotonic(&self) -> Duration {
        self.start.elapsed()
    }
}

/// What a fake program writes and the status it exits with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Its standard output.
    pub stdout: Vec<u8>,
    /// Its standard error.
    pub stderr: Vec<u8>,
    /// Its exit status.
    pub status: i32,
}

/// A fake program: from the command and the whole of its standard input, its output.
type Program = Arc<dyn Fn(Command, Vec<u8>) -> BoxFuture<'static, Output> + Send + Sync>;

/// A table of fake programs by name, in place of the host's.
#[derive(Clone, Default)]
pub struct Programs(Arc<Mutex<HashMap<String, Program>>>);

impl fmt::Debug for Programs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(lock(&self.0).keys()).finish()
    }
}

impl Programs {
    /// Runs `program` for the program `name`: it reads the whole of its standard input, then
    /// writes its output.
    pub fn insert<F, R>(&self, name: &str, program: F)
    where
        F: Fn(Command, Vec<u8>) -> R + Send + Sync + 'static,
        R: Future<Output = Output> + Send + 'static,
    {
        let program: Program = Arc::new(move |command, stdin| Box::pin(program(command, stdin)));
        lock(&self.0).insert(name.to_owned(), program);
    }
}

impl Proc for Programs {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        let program = lock(&self.0).get(&command.program).cloned();
        let program = program.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let (stdin, mut input) = tokio::io::duplex(1 << 16);
        let (mut output, stdout) = tokio::io::duplex(1 << 16);
        let (mut error, stderr) = tokio::io::duplex(1 << 16);
        let ran = tokio::spawn(async move {
            let mut read = Vec::new();
            input.read_to_end(&mut read).await?;
            let ran = program(command, read).await;
            let (out, err) =
                tokio::join!(output.write_all(&ran.stdout), error.write_all(&ran.stderr));
            out?;
            err?;
            io::Result::Ok(ran.status)
        });
        Ok(Process {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            status: Box::pin(async move { ran.await.map_err(io::Error::other)? }),
        })
    }
}

/// Adds a host's instance of a native component the test supplies to the host's kernel, given
/// the host and the kernel.
type Make = Arc<dyn Fn(&str, crate::Builder) -> crate::Builder + Send + Sync>;

/// Adds a host's blob store the test supplies to the host's kernel, given the host, the kernel
/// and the directory of the release.
type Blob =
    Arc<dyn Fn(&str, crate::Builder, PathBuf) -> BoxFuture<'static, crate::Builder> + Send + Sync>;

/// An edit of a component's declaration.
type Edit = Box<dyn FnOnce(&mut Component) + Send>;

/// Builds a [`Locket`].
#[must_use]
pub struct Builder {
    seed: u64,
    hosts: Vec<Name>,
    /// The hosts started without the declaration.
    undeclared: HashSet<Name>,
    /// Each component, and the file of its WebAssembly; `None` for a native one.
    components: BTreeMap<Name, (Component, Option<PathBuf>)>,
    /// What makes each native component the test supplies, in the order the test adds them.
    natives: Vec<(Name, Make)>,
    /// The native component that is each host's blob store, and what makes it, where the test
    /// supplies one.
    blob: Option<(Name, Blob)>,
    edits: Vec<(Name, Edit)>,
    programs: Programs,
    iroh: bool,
    /// The store hosts, in order.
    stores: Vec<Name>,
    /// The topics the test states beside locket's own, and what each keeps.
    topics: BTreeMap<Topic, Keep>,
    /// The stand-in for each vendor's host a component's `wasi:http/client` reaches.
    vendors: BTreeMap<String, Vendor>,
}

/// The components of WebAssembly of a release, in memory: the blob store of a host of a test
/// that supplies none. It serves no other host.
#[derive(Debug, Clone, Default)]
struct Release(Arc<HashMap<Hash, Bytes>>);

impl Store for Release {
    fn read(&self, hash: Hash) -> BoxFuture<'static, Result<Bytes>> {
        let read = self.0.get(&hash).cloned();
        Box::pin(async move {
            read.ok_or_else(|| Error::Retry(format!("blob {hash} is not in the release")))
        })
    }

    fn serve(&self, stream: Stream) -> BoxFuture<'static, ()> {
        drop(stream);
        Box::pin(async {})
    }
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("seed", &self.seed)
            .field("hosts", &self.hosts)
            .field("components", &self.components.keys().collect::<Vec<_>>())
            .field("programs", &self.programs)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Derives every key and all randomness from `seed`; 0 where unset.
    pub fn seed(mut self, seed: u64) -> Builder {
        self.seed = seed;
        self
    }

    /// Adds the host `name`, which runs the native components `kernel` and `proc`.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no [`Name`].
    pub fn host(mut self, name: &str) -> Builder {
        self.hosts.push(self::name(name));
        self
    }

    /// Adds the host `name` as [`Builder::host`] does, which [`Builder::build`] starts but does
    /// not hand the declaration: a host that waits for one.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no [`Name`].
    pub fn undeclared(mut self, name: &str) -> Builder {
        self.undeclared.insert(self::name(name));
        self.host(name)
    }

    /// Adds the component `name`, whose WebAssembly is the file at `wasm`, on `hosts`. Its world
    /// is the interfaces it imports and exports; it has no grants and holds [`MEMORY`].
    ///
    /// # Panics
    ///
    /// Panics where `name` or a host is no [`Name`].
    pub fn component(mut self, name: &str, wasm: impl Into<PathBuf>, hosts: &[&str]) -> Builder {
        let component = component(Source::Native, World::default(), hosts);
        self.components
            .insert(self::name(name), (component, Some(wasm.into())));
        self
    }

    /// Adds the native component `make` makes for each of `hosts`, given the host and its
    /// kernel, whose world is `world`. One the contract names holds the grants the contract
    /// states for it.
    ///
    /// # Panics
    ///
    /// Panics where a host or the component's name is no [`Name`].
    pub fn native<N: Native>(
        self,
        hosts: &[&str],
        world: World,
        make: impl Fn(&str, Kernel) -> N + Send + Sync + 'static,
    ) -> Builder {
        let make: Make = Arc::new(move |host, kernel| {
            let native = make(host, kernel.kernel());
            kernel.native(native)
        });
        self.placed(N::NAME, hosts, world, make)
    }

    /// Adds the native component `make` makes for each of `hosts`, given the host and its
    /// kernel, which handles its requests, as [`Builder::native`] does.
    ///
    /// # Panics
    ///
    /// As [`Builder::native`].
    pub fn handler<H: Handler>(
        self,
        hosts: &[&str],
        world: World,
        make: impl Fn(&str, Kernel) -> H + Send + Sync + 'static,
    ) -> Builder {
        let make: Make = Arc::new(move |host, kernel| {
            let handler = make(host, kernel.kernel());
            kernel.handler(handler)
        });
        self.placed(H::NAME, hosts, world, make)
    }

    /// Places the native component `native`, whose world is `world`, on `hosts`, each made by
    /// `make`.
    fn placed(mut self, native: &str, hosts: &[&str], world: World, make: Make) -> Builder {
        let native = name(native);
        self.components.insert(
            native.clone(),
            (component(Source::Native, world, hosts), None),
        );
        self.natives.push((native, make));
        self
    }

    /// Adds the native component `make` makes for every host, given the host, its kernel and the
    /// directory of the release, as each host's blob store: the host reads its components from
    /// it, and serves it to the others. Its world and grants are the contract's. It is made after
    /// each native component of [`Builder::native`] and [`Builder::handler`].
    ///
    /// # Panics
    ///
    /// Panics where the component's name is no [`Name`].
    pub fn blob<B, F>(
        mut self,
        make: impl Fn(&str, Kernel, PathBuf) -> F + Send + Sync + 'static,
    ) -> Builder
    where
        B: Native + Store + Clone,
        F: Future<Output = B> + Send + 'static,
    {
        let make = Arc::new(make);
        let blob: Blob = Arc::new(move |host, kernel, release| {
            let made = make(host, kernel.kernel(), release);
            Box::pin(async move {
                let blob = made.await;
                kernel.native(blob.clone()).store(blob)
            })
        });
        self.blob = Some((name(B::NAME), blob));
        self
    }

    /// Edits the declaration of the component `name`: its world, grants, settings, names,
    /// memory.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no [`Name`].
    pub fn edit(
        mut self,
        name: &str,
        edit: impl FnOnce(&mut Component) + Send + 'static,
    ) -> Builder {
        self.edits.push((self::name(name), Box::new(edit)));
        self
    }

    /// Runs `program` for the program `name` on every host.
    pub fn program<F, R>(self, name: &str, program: F) -> Builder
    where
        F: Fn(Command, Vec<u8>) -> R + Send + Sync + 'static,
        R: Future<Output = Output> + Send + 'static,
    {
        self.programs.insert(name, program);
        self
    }

    /// Joins the kernels by iroh endpoints on loopback in place of the network in memory.
    pub fn iroh(mut self) -> Builder {
        self.iroh = true;
        self
    }

    /// Makes `hosts`, in order, the store hosts; none where unset.
    ///
    /// # Panics
    ///
    /// Panics where a host is no [`Name`].
    pub fn stores(mut self, hosts: &[&str]) -> Builder {
        self.stores = hosts.iter().map(|&host| name(host)).collect();
        self
    }

    /// Answers each request a component's `wasi:http/client` sends to `host`, which its grant
    /// allows, with `handler`: from the request, its body read whole, the response. A request to
    /// a host with no stand-in is refused, never sent to the network.
    pub fn vendor<F, R>(mut self, host: &str, handler: F) -> Builder
    where
        F: Fn(http::Request<Bytes>) -> R + Send + Sync + 'static,
        R: Future<Output = http::Response<Bytes>> + Send + 'static,
    {
        let vendor: Vendor = Arc::new(move |request| Box::pin(handler(request)));
        self.vendors.insert(host.to_owned(), vendor);
        self
    }

    /// States the topic `name`, a container's included, beside locket's own, keeping `keep`.
    ///
    /// # Panics
    ///
    /// Panics where `name` is no [`Topic`].
    pub fn topic(mut self, name: &str, keep: Keep) -> Builder {
        self.topics.insert(name.parse().expect("a topic"), keep);
        self
    }

    /// Starts the hosts, each with the components of WebAssembly as its release, and hands
    /// each but the undeclared ones the declaration, signed.
    ///
    /// # Panics
    ///
    /// Panics where a component's file does not read or compile, or a host does not start or
    /// refuses the declaration.
    pub async fn build(self) -> Locket {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let root = root(self.seed);
        let network = Network::new(self.seed);
        let mut declaration = Declaration {
            locket: NAME,
            serial: 1,
            hosts: BTreeMap::new(),
            stores: self.stores.clone(),
            components: BTreeMap::new(),
            topics: locket::keep().into_iter().chain(self.topics).collect(),
            issuer: None,
        };
        let hosts: Vec<&str> = self.hosts.iter().map(Name::as_str).collect();
        let mut own = vec![
            (name(native::KERNEL), native::kernel()),
            (name(native::PROC), native::proc()),
        ];
        own.extend(
            self.blob
                .iter()
                .map(|(blob, _)| (blob.clone(), native::blob())),
        );
        for (native, world) in own {
            let component = component(Source::Native, world, &hosts);
            declaration.components.insert(native, component);
        }
        let release = directory.path().join("release");
        std::fs::create_dir_all(&release).expect("the release directory is created");
        let mut compiled = Vec::new();
        let mut released = HashMap::new();
        for (name, (mut component, wasm)) in self.components {
            if let Some(path) = wasm {
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
                let hash = Hash::of(&bytes);
                let wasm = runtime::compile(hash, bytes.clone().into()).await;
                let wasm = wasm.unwrap_or_else(|error| {
                    panic!("`{}` does not compile: {error:#}", path.display())
                });
                component.world = world(&wasm);
                component.source = Source::Blob(Object {
                    hash,
                    size: bytes.len() as u64,
                });
                let file = release.join(name.as_str());
                std::fs::create_dir_all(&file).expect("the release directory is created");
                std::fs::write(file.join("component.wasm"), &bytes)
                    .expect("the release is written");
                released.insert(hash, Bytes::from(bytes));
                compiled.push(wasm);
            }
            declaration.components.insert(name, component);
        }
        let released = Release(Arc::new(released));
        for (name, edit) in self.edits {
            let component = declaration.components.get_mut(&name);
            edit(component.unwrap_or_else(|| panic!("no component `{name}` to edit")));
        }
        let containers: Vec<Topic> = declaration.containers().into_iter().cloned().collect();
        for (name, _, grants) in native::components(&containers) {
            if let Some(native) = declaration.components.get_mut(&name) {
                native.grants = grants;
            }
        }
        let lookup = MemoryLookup::new();
        let mut kernels = BTreeMap::new();
        for name in &self.hosts {
            let names = Names {
                locket: NAME,
                host: name.clone(),
            };
            let credential = Credential::new(&root, names, None);
            let host = Host {
                id: credential.seed().id().into(),
                platform: Platform::X86_64Linux,
                system: None,
                machine: None,
            };
            declaration.hosts.insert(name.clone(), host);
            let directories = directories(directory.path(), name);
            granted(&declaration, name, &directories.root);
            let mut kernel = if self.iroh {
                let key = credential.seed().endpoint_key();
                Kernel::host(
                    credential,
                    Iroh::new(endpoint(key, &lookup).await),
                    directories,
                )
            } else {
                let wire = network.wire(EndpointId::from(credential.seed().id()));
                Kernel::host(credential, wire, directories)
            };
            for (native, make) in &self.natives {
                if declaration.components[native].runs_on(name) {
                    kernel = make(name, kernel);
                }
            }
            let kernel = match &self.blob {
                Some((_, blob)) => blob(name, kernel, release.clone()).await,
                None => kernel.store(released.clone()),
            };
            let kernel = kernel
                .vendors(self.vendors.clone())
                .stderr()
                .proc(self.programs.clone())
                .clock(Paused::new(EPOCH))
                .seed(self.seed)
                .start()
                .unwrap_or_else(|error| panic!("`{name}` does not start: {error}"));
            kernels.insert(name.clone(), kernel);
        }
        let locket = Locket {
            network,
            root,
            hosts: kernels,
            declaration,
            compiled,
            directory,
        };
        let signed = locket.sign(&locket.declaration);
        for (name, kernel) in &locket.hosts {
            if self.undeclared.contains(name) {
                continue;
            }
            if let Err(error) = kernel.declare(signed.clone()) {
                panic!("`{name}` refused the declaration: {error}");
            }
        }
        locket
    }
}

/// Returns an endpoint on loopback under `key`, which `lookup` finds.
async fn endpoint(key: identity::SecretKey, lookup: &MemoryLookup) -> iroh::Endpoint {
    let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(key)
        .relay_mode(iroh::RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("loopback is a bind address")
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("the endpoint binds");
    lookup.add_endpoint_info(endpoint.addr());
    endpoint
}

/// Makes each path the `filesystem` grant of a component on the host `host` names, under the
/// host's `root`, as the kernel maps a granted path.
///
/// # Panics
///
/// Panics where a directory is not made.
fn granted(declaration: &Declaration, host: &str, root: &Path) {
    let placed = declaration.components.values();
    let placed = placed.filter(|component| component.runs_on(host));
    for path in placed.flat_map(|component| component.grants.filesystem.keys()) {
        let path = root.join(path.trim_start_matches('/'));
        std::fs::create_dir_all(&path)
            .unwrap_or_else(|error| panic!("`{}` is not made: {error}", path.display()));
    }
}

/// Returns the name `text`.
///
/// # Panics
///
/// Panics where `text` is no [`Name`].
fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Returns the root seed of the test locket of `seed`.
fn root(seed: u64) -> Seed<Root> {
    let bytes = blake3::derive_key("locket 2026-12-08 test root seed", &seed.to_le_bytes());
    Seed::from_hex(&hex::encode(bytes)).expect("64 hex characters are a seed")
}

/// Returns the directories of the host `name` under `directory`, created.
fn directories(directory: &Path, name: &str) -> Directories {
    let directories = Directories {
        root: directory.join(name).join("root"),
        state: directory.join(name).join("state"),
    };
    for path in [&directories.root, &directories.state] {
        std::fs::create_dir_all(path).expect("the kernel's directories are created");
    }
    directories
}

/// Returns a component of `source` on `hosts` with the world `world`, no grants and [`MEMORY`].
fn component(source: Source, world: World, hosts: &[&str]) -> Component {
    Component {
        source,
        world,
        hosts: hosts.iter().map(|&host| name(host)).collect(),
        names: Vec::new(),
        access: Vec::new(),
        settings: BTreeMap::new(),
        grants: Grants::default(),
        memory: MEMORY,
    }
}

/// Returns the world of `component`: the interfaces it imports and exports.
fn world(component: &wasmtime::component::Component) -> World {
    let (ty, engine) = (component.component_type(), runtime::engine());
    World {
        imports: ty
            .imports(engine)
            .map(|(name, _)| name.to_owned())
            .collect(),
        exports: ty
            .exports(engine)
            .map(|(name, _)| name.to_owned())
            .collect(),
    }
}

/// Hosts, in one process.
pub struct Locket {
    network: Network,
    root: Seed<Root>,
    hosts: BTreeMap<Name, Running>,
    declaration: Declaration,
    /// The components compiled, held while the locket runs them.
    compiled: Vec<Arc<wasmtime::component::Component>>,
    directory: tempfile::TempDir,
}

impl fmt::Debug for Locket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Locket")
            .field("hosts", &self.hosts.keys().collect::<Vec<_>>())
            .field("components", &self.compiled.len())
            .field("directory", &self.directory.path())
            .finish_non_exhaustive()
    }
}

impl Locket {
    /// Returns the builder of a locket of no hosts.
    pub fn builder() -> Builder {
        Builder {
            seed: 0,
            hosts: Vec::new(),
            undeclared: HashSet::new(),
            components: BTreeMap::new(),
            natives: Vec::new(),
            blob: None,
            edits: Vec::new(),
            programs: Programs::default(),
            iroh: false,
            stores: Vec::new(),
            topics: BTreeMap::new(),
            vendors: BTreeMap::new(),
        }
    }

    /// Returns the kernel of the host `name`.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host.
    pub fn host(&self, name: &str) -> &Kernel {
        self.hosts
            .get(name)
            .unwrap_or_else(|| panic!("no host `{name}`"))
    }

    /// Returns the root seed every key of the locket derives from.
    pub fn root(&self) -> &Seed<Root> {
        &self.root
    }

    /// Returns the network in memory between the kernels.
    pub fn network(&self) -> &Network {
        &self.network
    }

    /// Returns the declaration the locket was built with.
    pub fn declaration(&self) -> &Declaration {
        &self.declaration
    }

    /// Returns the directories of the host `name`. A path a component's `filesystem` grant names
    /// is under `root`, made before the host's components start: `/data` is `root.join("data")`.
    pub fn directories(&self, name: &str) -> Directories {
        directories(self.directory.path(), name)
    }

    /// Returns `declaration` signed by the locket's key.
    pub fn sign(&self, declaration: &Declaration) -> Signed {
        let key: Seed<Level> = self.root.child(&NAME);
        key.sign(declaration)
    }

    /// Hands each host `declaration`, signed.
    ///
    /// # Panics
    ///
    /// Panics where a host refuses it.
    pub fn declare(&self, declaration: &Declaration) {
        let signed = self.sign(declaration);
        for (name, kernel) in &self.hosts {
            if let Err(error) = kernel.declare(signed.clone()) {
                panic!("`{name}` refused the declaration: {error}");
            }
        }
    }

    /// Sends `request` as the component of the host `host` that imports `wasi:http/handler`
    /// does: to the component that serves its authority's name, from the person its bearer
    /// token names.
    ///
    /// # Panics
    ///
    /// Panics where the locket has no such host, or the declaration places no component that
    /// imports `wasi:http/handler` on it.
    pub async fn http(
        &self,
        host: &str,
        request: http::Request<wasmtime_wasi_http::WasiBody>,
    ) -> http::Response<wasmtime_wasi_http::WasiBody> {
        let kernel = self.host(host).inner().expect("a started kernel runs");
        let edge = self.declaration.components.iter().find(|(_, component)| {
            let imports = &component.world.imports;
            component.runs_on(host) && imports.iter().any(|import| import == HTTP_HANDLER)
        });
        let (edge, _) = edge.unwrap_or_else(|| panic!("no component of `{host}` is at the edge"));
        match kernel.route_http(edge, request).await {
            Ok(response) => response,
            Err(error) => crate::web::status(match error {
                wasmtime_wasi_http::Error::DestinationNotFound => http::StatusCode::NOT_FOUND,
                wasmtime_wasi_http::Error::HttpRequestUriInvalid => http::StatusCode::BAD_REQUEST,
                _ => http::StatusCode::BAD_GATEWAY,
            }),
        }
    }

    /// Waits until every component of every host runs.
    ///
    /// # Panics
    ///
    /// Panics where one has not run after a minute of tokio's time.
    pub async fn running(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let statuses: Vec<_> = self.hosts.values().map(|kernel| kernel.status()).collect();
            let waiting: Vec<_> = statuses
                .iter()
                .flat_map(|status| {
                    let waiting = status.components.iter();
                    let waiting = waiting.filter(|(_, state)| **state != State::Running);
                    waiting.map(move |(name, state)| (&status.host, name, state))
                })
                .collect();
            if waiting.is_empty() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "components do not run: {waiting:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
