//! The blob store a host holds closures in: [`Store`], which adds a system's closure from nix's
//! store, keeps the closures it is given under tags, fetches the ones it lacks, and serves them,
//! routed on [`ALPN`](crate::ALPN).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt as _;
use identity::{EndpointId, Format as _};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh_blobs::api::TempTag;
use iroh_blobs::api::blobs::AddBytesOptions;
use iroh_blobs::api::remote::LocalInfo;
use iroh_blobs::get::request::get_hash_seq_and_sizes;
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::{ALPN, BlobFormat, BlobsProtocol, HashAndFormat};
use nix::{Daemon, System};
use tokio_util::io::ReaderStream;

use crate::closure::{Closure, Metadata};
use crate::error::{Error, Result};

/// How often the store collects the blobs no tag holds.
const COLLECT: Duration = Duration::from_hours(1);

/// The length of the pipe a NAR crosses from the daemon into the store.
const PIPE: usize = 64 * 1024;

/// The longest hash sequence the store reads the sizes of: 32 bytes for each of a million paths.
const SEQUENCE: u64 = 32 << 20;

/// The blob store a host holds closures in, and the iroh-blobs protocol that serves them.
///
/// [`Store::add`] adds a system's closure from nix's store, [`Store::keep`] holds exactly the
/// closures it is given under tags, [`Store::fetch`] fetches a closure the store lacks from the
/// closure's other holders, and iroh-blobs collects every blob no tag holds, hourly. As a
/// protocol handler the store serves what it holds and refuses every write into it.
///
/// # Examples
///
/// An object host, keeping and fetching the closures the log references:
///
/// ```no_run
/// use std::collections::BTreeSet;
///
/// use identity::EndpointId;
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use object::Closure;
/// use object::server::Store;
///
/// # async fn hold(endpoint: Endpoint, referenced: BTreeSet<Closure>, builder: EndpointId) -> object::Result<()> {
/// let store = Store::open("/var/lib/belmont/blobs").await?;
/// let router = Router::builder(endpoint.clone()).accept(object::ALPN, store.clone()).spawn();
/// store.keep(&referenced).await?;
/// for closure in &referenced {
///     store.fetch(*closure, &endpoint, [builder]).await?;
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Store {
    blobs: FsStore,
    protocol: BlobsProtocol,
    dir: PathBuf,
}

impl Store {
    /// Opens the store in `dir`, creating it when absent.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the store fails to open.
    pub async fn open(dir: impl AsRef<Path>) -> Result<Store> {
        let dir = dir.as_ref().to_owned();
        let mut options = Options::new(&dir);
        options.gc = Some(GcConfig {
            interval: COLLECT,
            add_protected: None,
        });
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .map_err(iroh_blobs::api::Error::other)?;
        let protocol = BlobsProtocol::new(&blobs, None);
        Ok(Store {
            blobs,
            protocol,
            dir,
        })
    }

    /// Adds the closure of `system` from the store `daemon` holds: its metadata, then each path's
    /// NAR, as each streams from the daemon, then the hash sequence over them all. Returns the
    /// temporary tag that holds the closure, whose hash is the closure's.
    ///
    /// Equal closures add as equal hash sequences. The closure stays while the tag lives, or while
    /// [`Store::keep`] keeps it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the daemon fails to read the closure, and [`Error::Store`] when the
    /// store fails to take a blob.
    pub async fn add(&self, system: &System, daemon: &mut Daemon) -> Result<TempTag> {
        let metadata = Metadata(system.store_path().closure(daemon).await?);
        let mut held = vec![self.blobs.add_bytes(metadata.encode()).temp_tag().await?];
        for path_info in &metadata.0 {
            let (nar, sink) = tokio::io::simplex(PIPE);
            let add = async {
                self.blobs
                    .add_stream(ReaderStream::new(nar))
                    .await
                    .temp_tag()
                    .await
            };
            let (added, sent) = tokio::join!(add, daemon.nar_from_path(path_info, sink));
            sent?;
            held.push(added?);
        }
        let sequence: HashSeq = held.iter().map(TempTag::hash).collect();
        let options = AddBytesOptions {
            data: sequence.into_inner(),
            format: BlobFormat::HashSeq,
        };
        Ok(self.blobs.add_bytes_with_opts(options).temp_tag().await?)
    }

    /// Holds exactly `closures` under tags, each named by its hash: tags the closures it lacks
    /// and removes the tags of every other, so the collector takes what no closure holds.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the store fails to list or write a tag.
    pub async fn keep(&self, closures: &BTreeSet<Closure>) -> Result<()> {
        let wanted: BTreeMap<String, Closure> = closures
            .iter()
            .map(|closure| (closure.to_string(), *closure))
            .collect();
        let tags = self.blobs.tags();
        let mut held = BTreeSet::new();
        let mut listed = tags.list().await.map_err(iroh_blobs::api::Error::from)?;
        while let Some(tag) = listed.next().await {
            let name = String::from_utf8_lossy(tag?.name.as_ref()).into_owned();
            if wanted.contains_key(&name) {
                held.insert(name);
            } else {
                tags.delete(&name).await?;
            }
        }
        for (name, closure) in wanted {
            if !held.contains(&name) {
                tags.set(&name, HashAndFormat::hash_seq(closure.into()))
                    .await?;
            }
        }
        Ok(())
    }

    /// Fetches `closure` whole when the store lacks any of it, from the first of `providers` that
    /// serves it, each dialled with `endpoint`.
    ///
    /// A fetch reads the closure's size first, and a disk without room for the bytes it lacks
    /// refuses it before anything is written.
    ///
    /// # Errors
    ///
    /// [`Error::Full`] when the disk lacks room, [`Error::Connect`] and [`Error::Fetch`] when no
    /// provider serves the closure, the last provider's refusal, and [`Error::Store`] when the
    /// store fails.
    pub async fn fetch(
        &self,
        closure: Closure,
        endpoint: &Endpoint,
        providers: impl IntoIterator<Item = EndpointId>,
    ) -> Result<()> {
        let content = HashAndFormat::hash_seq(closure.into());
        let _held = self
            .blobs
            .tags()
            .temp_tag(content)
            .await
            .map_err(iroh_blobs::api::Error::from)?;
        if self.local(content).await?.is_complete() {
            return Ok(());
        }
        let mut refusal = Error::Layout {
            closure,
            found: "no holder to fetch it from".to_owned(),
        };
        for provider in providers {
            match self.fetch_from(closure, endpoint, provider).await {
                Ok(()) => return Ok(()),
                Err(error @ Error::Full { .. }) => return Err(error),
                Err(error) => refusal = error,
            }
        }
        Err(refusal)
    }

    /// Fetches `closure` from `provider`, once the disk holds room for the bytes the store lacks.
    async fn fetch_from(
        &self,
        closure: Closure,
        endpoint: &Endpoint,
        provider: EndpointId,
    ) -> Result<()> {
        let connection: Connection =
            endpoint
                .connect(provider, ALPN)
                .await
                .map_err(|source| Error::Connect {
                    provider,
                    source: Box::new(source),
                })?;
        let fetch = |source| Error::Fetch {
            closure,
            provider,
            source: Box::new(source),
        };
        let (sequence, sizes) =
            get_hash_seq_and_sizes(&connection, &closure.into(), SEQUENCE, None)
                .await
                .map_err(fetch)?;
        let content = HashAndFormat::hash_seq(closure.into());
        let local = self.local(content).await?.local_bytes();
        let total = sizes.iter().sum::<u64>() + 32 * sequence.len() as u64;
        let needed = total.saturating_sub(local);
        let available = self.available()?;
        if needed > available {
            return Err(Error::Full {
                closure,
                needed,
                available,
            });
        }
        self.blobs
            .remote()
            .fetch(connection, content)
            .complete()
            .await
            .map_err(fetch)?;
        Ok(())
    }

    /// Returns what the store holds of `content`.
    async fn local(&self, content: HashAndFormat) -> Result<LocalInfo> {
        self.blobs
            .remote()
            .local(content)
            .await
            .map_err(|error| iroh_blobs::api::Error::other(error).into())
    }

    /// Returns the bytes free to this process on the store's disk.
    fn available(&self) -> Result<u64> {
        let disk = rustix::fs::statvfs(&self.dir).map_err(|source| Error::Disk {
            path: self.dir.clone(),
            source: source.into(),
        })?;
        Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
    }

    /// Writes what the store holds in memory to disk, and closes it.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the store fails to answer.
    pub async fn shutdown(&self) -> Result<()> {
        self.blobs
            .shutdown()
            .await
            .map_err(iroh_blobs::api::Error::from)?;
        Ok(())
    }
}

impl ProtocolHandler for Store {
    /// Serves the blobs the store holds over `connection`, and refuses every write into it.
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        self.protocol.accept(connection).await
    }

    /// Ends the protocol's work.
    async fn shutdown(&self) {
        self.protocol.shutdown().await;
    }
}
