//! A host's homes: [`ProtectCallbackHandler`], made before the blob store; [`Builder`], which
//! spawns docs and gossip on the store; and [`Server`], which serves both protocols to the homes'
//! peers and runs every home.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::try_join_all;
use iroh::endpoint::{Accepting, Connection};
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointId};
use iroh_blobs::Hash;
use iroh_blobs::api::Store;
use iroh_blobs::store::{ProtectCb, ProtectOutcome};
use iroh_docs::protocol::Docs;
use iroh_docs::store::DownloadPolicy;
use iroh_docs::{Author, Capability, NamespaceSecret};
use iroh_gossip::net::Gossip;
use tokio::sync::{mpsc, oneshot, watch};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::sync::{Home, Versions};

/// The period of the full pass and the sync with each peer that back the live events. A pass
/// that finds nothing changed costs about 0.2 s at 20,000 files.
const RESCAN: Duration = Duration::from_mins(5);

/// The error code a connection from outside the peers is closed with.
const REFUSED: u32 = 1;

/// A request of the collector: the hashes the docs entries protect, answered with the content
/// hashes the versions among them name.
type Request = (HashSet<Hash>, oneshot::Sender<Vec<Hash>>);

/// One user's home as this host declares it.
pub struct Config {
    /// The home's directory.
    pub root: PathBuf,
    /// The document's namespace secret, shared by every host of the user.
    pub namespace: Zeroizing<[u8; 32]>,
    /// This host's author secret in the document.
    pub author: Zeroizing<[u8; 32]>,
    /// This host's name, which its conflict copies carry.
    pub host: String,
    /// The user's other hosts, which follow the cluster's declaration.
    pub peers: watch::Receiver<BTreeSet<EndpointId>>,
    /// The paths below the root that never sync: the destinations of sealed files.
    pub excluded: BTreeSet<PathBuf>,
}

impl fmt::Debug for Config {
    /// Writes the home's root, host, peers and excluded paths; the keys stay out.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("root", &self.root)
            .field("host", &self.host)
            .field("peers", &*self.peers.borrow())
            .field("excluded", &self.excluded)
            .finish_non_exhaustive()
    }
}

/// The collector's side of the homes, made before the blob store, as iroh-docs' own
/// [`ProtectCallbackHandler`](iroh_docs::engine::ProtectCallbackHandler) is.
#[derive(Debug)]
pub struct ProtectCallbackHandler {
    docs: iroh_docs::engine::ProtectCallbackHandler,
    requests: mpsc::Receiver<Request>,
}

impl ProtectCallbackHandler {
    /// Returns the handler, for [`Server::builder`], and the callback, for the blob store's
    /// collector. The callback protects every version a docs entry names and every content a
    /// version names. A collection waits for the [`Server`] to run, and is skipped once it is
    /// dropped.
    #[must_use]
    pub fn new() -> (ProtectCallbackHandler, ProtectCb) {
        let (docs, entries) = iroh_docs::engine::ProtectCallbackHandler::new();
        let (sender, requests) = mpsc::channel::<Request>(1);
        let callback: ProtectCb = Arc::new(move |live| {
            let entries = Arc::clone(&entries);
            let sender = sender.clone();
            Box::pin(async move {
                if let ProtectOutcome::Abort = entries(&mut *live).await {
                    return ProtectOutcome::Abort;
                }
                let (reply, answer) = oneshot::channel();
                if sender.send((live.clone(), reply)).await.is_err() {
                    return ProtectOutcome::Abort;
                }
                match answer.await {
                    Ok(contents) => {
                        live.extend(contents);
                        ProtectOutcome::Continue
                    }
                    Err(_) => ProtectOutcome::Abort,
                }
            })
        });
        (ProtectCallbackHandler { docs, requests }, callback)
    }
}

/// Builds a [`Server`]: the homes it runs and the period of its full pass.
#[derive(Debug)]
pub struct Builder {
    dir: PathBuf,
    handler: ProtectCallbackHandler,
    homes: Vec<Config>,
    rescan: Duration,
}

impl Builder {
    /// Adds a home.
    #[must_use]
    pub fn home(mut self, config: Config) -> Builder {
        self.homes.push(config);
        self
    }

    /// Sets the period of the full pass and the sync with each peer that back the live events:
    /// five minutes unless set.
    #[must_use]
    pub fn rescan(mut self, period: Duration) -> Builder {
        self.rescan = period;
        self
    }

    /// Spawns gossip and docs on `endpoint` over `store`, which collects with the callback of
    /// this builder's handler, and opens each home's document as its host's author.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the state directory or a home's root is unreadable, and
    /// [`Error::Docs`] when the docs store fails to open or to import a key.
    pub async fn spawn(self, endpoint: &Endpoint, store: &Store) -> Result<Server> {
        let docs_dir = self.dir.join("docs");
        tokio::fs::create_dir_all(&docs_dir)
            .await
            .map_err(Error::io(&docs_dir))?;
        let gossip = Gossip::builder().spawn(endpoint.clone());
        let docs = Docs::persistent(docs_dir)
            .protect_handler(self.handler.docs)
            .spawn(endpoint.clone(), store.clone(), gossip.clone())
            .await?;
        let versions = Versions::new(store.clone());
        let downloader = store.downloader(endpoint);
        let mut peers = Vec::with_capacity(self.homes.len());
        let mut homes = Vec::with_capacity(self.homes.len());
        for config in self.homes {
            let author = Author::from_bytes(&config.author);
            let id = author.id();
            docs.author_import(author).await?;
            let secret = NamespaceSecret::from_bytes(&config.namespace);
            let doc = docs.import_namespace(Capability::Write(secret)).await?;
            doc.set_download_policy(DownloadPolicy::NothingExcept(Vec::new()))
                .await?;
            let root = tokio::fs::canonicalize(&config.root)
                .await
                .map_err(Error::io(&config.root))?;
            let metadata = tokio::fs::metadata(&root).await.map_err(Error::io(&root))?;
            peers.push(config.peers.clone());
            homes.push(Home {
                owner: (metadata.uid(), metadata.gid()),
                root,
                host: config.host,
                author: id,
                doc,
                store: store.clone(),
                versions: versions.clone(),
                downloader: downloader.clone(),
                peers: config.peers,
                excluded: config.excluded,
                rescan: self.rescan,
                last: Mutex::default(),
            });
        }
        Ok(Server {
            docs,
            gossip,
            peers: Arc::from(peers),
            homes,
            versions,
            requests: self.handler.requests,
        })
    }
}

/// A host's homes: iroh-docs and iroh-gossip on the host's endpoint and blob store, and each
/// home's sync between its directory and its document.
///
/// # Examples
///
/// The host process opens the blob store with the handler's callback, spawns the homes on it,
/// mounts their protocols, and runs them:
///
/// ```no_run
/// use std::time::Duration;
///
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use iroh_blobs::BlobsProtocol;
/// use iroh_blobs::store::fs::FsStore;
///
/// # async fn host(endpoint: Endpoint, config: home::Config) -> anyhow::Result<()> {
/// let (handler, protect) = home::ProtectCallbackHandler::new();
/// let mut options = iroh_blobs::store::fs::options::Options::new("/var/lib/belmont/blobs".as_ref());
/// options.gc = Some(iroh_blobs::store::GcConfig { interval: Duration::from_hours(1), add_protected: Some(protect) });
/// let store = FsStore::load_with_opts("/var/lib/belmont/blobs/blobs.db".into(), options).await?;
/// let homes = home::Server::builder("/var/lib/belmont/home", handler)
///     .home(config)
///     .spawn(&endpoint, &store)
///     .await?;
/// let router = Router::builder(endpoint)
///     .accept(iroh_blobs::ALPN, BlobsProtocol::new(&store, None))
///     .accept(home::DOCS_ALPN, homes.docs())
///     .accept(home::GOSSIP_ALPN, homes.gossip())
///     .spawn();
/// homes.run().await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Server {
    docs: Docs,
    gossip: Gossip,
    peers: Arc<[watch::Receiver<BTreeSet<EndpointId>>]>,
    homes: Vec<Home>,
    versions: Versions,
    requests: mpsc::Receiver<Request>,
}

impl Server {
    /// Returns a builder whose homes keep their docs store in `dir` and protect their blobs
    /// through `handler`.
    pub fn builder(dir: impl Into<PathBuf>, handler: ProtectCallbackHandler) -> Builder {
        Builder {
            dir: dir.into(),
            handler,
            homes: Vec::new(),
            rescan: RESCAN,
        }
    }

    /// Returns the docs protocol, for [`DOCS_ALPN`](crate::DOCS_ALPN), which accepts the homes'
    /// peers and closes every other connection.
    #[must_use]
    pub fn docs(&self) -> impl ProtocolHandler + use<> {
        Peers {
            protocol: self.docs.clone(),
            peers: Arc::clone(&self.peers),
        }
    }

    /// Returns the gossip protocol, for [`GOSSIP_ALPN`](crate::GOSSIP_ALPN), which accepts the
    /// homes' peers and closes every other connection.
    #[must_use]
    pub fn gossip(&self) -> impl ProtocolHandler + use<> {
        Peers {
            protocol: self.gossip.clone(),
            peers: Arc::clone(&self.peers),
        }
    }

    /// Runs every home, and answers the collector.
    ///
    /// # Errors
    ///
    /// The first home's failure to subscribe to, sync or watch its home.
    pub async fn run(self) -> Result<()> {
        let Server {
            homes,
            versions,
            mut requests,
            ..
        } = self;
        let collector = async {
            while let Some((live, reply)) = requests.recv().await {
                reply.send(versions.contents(&live).await).ok();
            }
            Ok(())
        };
        let homes = try_join_all(homes.into_iter().map(Home::run));
        tokio::try_join!(collector, homes).map(|_| ())
    }
}

/// A protocol that accepts the endpoints of `peers` alone: the peers of any home, as they are
/// when the connection opens.
#[derive(Debug, Clone)]
struct Peers<P> {
    protocol: P,
    peers: Arc<[watch::Receiver<BTreeSet<EndpointId>>]>,
}

impl<P: ProtocolHandler> ProtocolHandler for Peers<P> {
    /// Returns the connection when its endpoint is a peer, and closes it otherwise.
    async fn on_accepting(&self, accepting: Accepting) -> Result<Connection, AcceptError> {
        let connection = self.protocol.on_accepting(accepting).await?;
        let endpoint = connection.remote_id();
        if self
            .peers
            .iter()
            .any(|peers| peers.borrow().contains(&endpoint))
        {
            Ok(connection)
        } else {
            connection.close(REFUSED.into(), b"not a peer");
            Err(AcceptError::from_err(Error::Refused { endpoint }))
        }
    }

    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        self.protocol.accept(connection).await
    }

    async fn shutdown(&self) {
        self.protocol.shutdown().await;
    }
}
