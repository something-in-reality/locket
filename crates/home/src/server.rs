//! A host's homes: [`ProtectCallbackHandler`], made before the blob store; [`Builder`], which
//! spawns the docs engine on the store; and [`Server`], which serves each document's sync to that
//! document's peers and runs every home.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::try_join_all;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointId};
use iroh_blobs::Hash;
use iroh_blobs::api::Store;
use iroh_blobs::store::{ProtectCb, ProtectOutcome};
use iroh_docs::actor::SyncHandle;
use iroh_docs::engine::{DefaultAuthorStorage, Engine};
use iroh_docs::net::{AbortReason, AcceptOutcome};
use iroh_docs::protocol::Docs;
use iroh_docs::{Author, Capability, NamespaceId, NamespaceSecret};
use iroh_gossip::net::Gossip;
use tokio::sync::{mpsc, oneshot, watch};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::sync::{Home, Versions};

/// The period of the full pass and the sync with each peer that back the live events. A pass
/// that finds nothing changed costs about 0.2 s at 20,000 files.
const RESCAN: Duration = Duration::from_mins(5);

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

    /// Spawns the docs engine on `endpoint` over `store`, which collects with the callback of
    /// this builder's handler, and opens each home's document as its host's author, ready to
    /// sync.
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
        let downloader = store.downloader(endpoint);
        // The engine takes a gossip instance; no document joins a topic, so it stays idle.
        let engine = Engine::spawn(
            endpoint.clone(),
            Gossip::builder().spawn(endpoint.clone()),
            iroh_docs::store::Store::persistent(docs_dir.join("docs.redb"))?,
            store.clone(),
            downloader.clone(),
            DefaultAuthorStorage::Persistent(docs_dir.join("default-author")),
            Some(self.handler.docs),
        )
        .await?;
        let sync = engine.sync.clone();
        let docs = Docs::new(engine);
        let versions = Versions::new(store.clone());
        let mut documents = Vec::with_capacity(self.homes.len());
        let mut homes = Vec::with_capacity(self.homes.len());
        for config in self.homes {
            let author = Author::from_bytes(&config.author);
            let id = author.id();
            docs.author_import(author).await?;
            let secret = NamespaceSecret::from_bytes(&config.namespace);
            let doc = docs.import_namespace(Capability::Write(secret)).await?;
            sync.set_sync(doc.id(), true).await?;
            let root = tokio::fs::canonicalize(&config.root)
                .await
                .map_err(Error::io(&config.root))?;
            let metadata = tokio::fs::metadata(&root).await.map_err(Error::io(&root))?;
            documents.push((doc.id(), config.peers.clone()));
            homes.push(Home {
                owner: (metadata.uid(), metadata.gid()),
                root,
                host: config.host,
                author: id,
                doc,
                sync: sync.clone(),
                endpoint: endpoint.clone(),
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
            sync,
            documents: Arc::from(documents),
            homes,
            versions,
            requests: self.handler.requests,
        })
    }
}

/// A host's homes: iroh-docs on the host's endpoint and blob store, and each home's sync between
/// its directory and its document.
///
/// # Examples
///
/// The host process opens the blob store with the handler's callback, spawns the homes on it,
/// mounts their protocol, and runs them:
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
///     .spawn();
/// homes.run().await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Server {
    docs: Docs,
    sync: SyncHandle,
    documents: Arc<[(NamespaceId, watch::Receiver<BTreeSet<EndpointId>>)]>,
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

    /// Returns the docs protocol, for [`DOCS_ALPN`](crate::DOCS_ALPN), which syncs a document
    /// with that document's peers and refuses every other request.
    #[must_use]
    pub fn docs(&self) -> impl ProtocolHandler + use<> {
        Peers {
            docs: self.docs.clone(),
            sync: self.sync.clone(),
            documents: Arc::clone(&self.documents),
        }
    }

    /// Runs every home, and answers the collector.
    ///
    /// # Errors
    ///
    /// The first home's failure to subscribe to or watch its home.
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

/// The docs protocol over the host's documents: a sync request for one of them is served when
/// its endpoint is one of that document's peers, as they are when the request arrives. Its
/// shutdown is the docs engine's.
#[derive(Debug, Clone)]
struct Peers {
    docs: Docs,
    sync: SyncHandle,
    documents: Arc<[(NamespaceId, watch::Receiver<BTreeSet<EndpointId>>)]>,
}

impl ProtocolHandler for Peers {
    /// Serves the connection's sync request, or refuses it as iroh-docs refuses a document it
    /// lacks.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let documents = Arc::clone(&self.documents);
        let allowed = move |namespace: NamespaceId, endpoint: EndpointId| {
            let allowed = documents
                .iter()
                .any(|(id, peers)| *id == namespace && peers.borrow().contains(&endpoint));
            if !allowed {
                tracing::debug!(%endpoint, %namespace, "refused a sync request");
            }
            std::future::ready(if allowed {
                AcceptOutcome::Allow
            } else {
                AcceptOutcome::Reject(AbortReason::NotFound)
            })
        };
        iroh_docs::net::handle_connection(self.sync.clone(), connection, allowed, None)
            .await
            .map_err(AcceptError::from_err)?;
        Ok(())
    }

    async fn shutdown(&self) {
        self.docs.shutdown().await;
    }
}
