//! Where the locket's data is: one address, of a bucket or of a folder.
//!
//! | Below the address | |
//! |---|---|
//! | `log/` | the events ([`store`](crate::store)) |
//! | `files/<hash>` | the files of events ([`files`](crate::files)) |
//! | `backup/<host>/` | the backups of each host, which the database never opens |
//!
//! What a write returned for is there after a power cut: a bucket promises that, and a folder is
//! synced, the file and then its directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fmt, fs, io};

use futures::TryStreamExt as _;
use futures::future::BoxFuture;
use object_store::gcp::{GcpCredential, GoogleCloudStorageBuilder, GoogleConfigKey};
use object_store::local::LocalFileSystem;
use object_store::path::Path as Location;
use object_store::prefix::PrefixStore;
use object_store::{
    ClientConfigKey, CredentialProvider, ObjectStore, ObjectStoreExt as _, RetryConfig,
};
use serde::Deserialize;
use slatedb_common::clock::DefaultSystemClock;
use tokio::sync::Mutex;

use crate::error::Error;

/// The folder of the events.
pub(crate) const LOG: &str = "log";

/// The folder of the files of events.
pub(crate) const FILES: &str = "files";

/// Where Google exchanges a token of the database's for access to its bucket.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// How long before it ends an access is exchanged again.
const EARLY: Duration = Duration::from_secs(5 * 60);

/// How long Google has to answer the exchange.
const EXCHANGED: Duration = Duration::from_secs(10);

/// How long a request to a bucket takes at most: that of a large file goes on while its bytes come.
const REQUEST: &str = "1 day";

/// How long a bucket may send nothing. While it is sent a part of 10 MiB it sends nothing, so this is
/// how long that has. A connection that is gone ends sooner: reqwest has Linux end one whose bytes are
/// not acknowledged for 30 seconds (`TCP_USER_TIMEOUT`), and an idle one after a minute (keepalive).
const SILENT: &str = "5 minutes";

/// How long the storage has to answer when it is asked why it takes no event.
const PROBE: Duration = Duration::from_secs(4);

/// Returns a token that says who the database is, for the bucket's provider.
pub type Token = Arc<dyn Fn() -> schema::Result<String> + Send + Sync>;

/// Who the database is to the provider of its bucket.
#[derive(Clone)]
pub struct Identity {
    /// The audience of the token that the provider exchanges.
    pub audience: String,
    pub token: Token,
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("audience", &self.audience)
            .finish_non_exhaustive()
    }
}

/// Why an address names no storage.
#[derive(Debug, thiserror::Error)]
pub enum Unaddressed {
    #[error("the storage `{0}` is neither `gs://<bucket>` nor `file:///<folder>`")]
    Scheme(String),
    #[error("the folder of the storage `{address}` cannot be made")]
    Folder {
        address: String,
        #[source]
        source: io::Error,
    },
    #[error("the storage `{address}` cannot be reached so")]
    Store {
        address: String,
        #[source]
        source: object_store::Error,
    },
}

/// The storage at one address.
#[derive(Debug, Clone)]
pub struct Storage {
    address: String,
    pub(crate) objects: Arc<dyn ObjectStore>,
    /// The folder, for one that is a folder.
    folder: Option<PathBuf>,
    /// The host's time, as SlateDB takes it.
    pub(crate) clock: Arc<DefaultSystemClock>,
}

impl fmt::Display for Storage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.address)
    }
}

impl Storage {
    /// Returns the storage at `address`: a bucket, `gs://<bucket>`, reached as `identity` or, for a
    /// person, as Google's own programs are; or a folder, `file:///<folder>`, made if absent.
    pub fn open(address: &str, identity: Option<Identity>) -> Result<Storage, Unaddressed> {
        let failed = |source| Unaddressed::Store {
            address: address.to_owned(),
            source,
        };
        if let Some(bucket) = address.strip_prefix("gs://") {
            let (bucket, folder) = bucket.split_once('/').unwrap_or((bucket, ""));
            // Whoever asks knows best how long to go on, so an error is told after a few attempts,
            // however long each of them took.
            let retry = RetryConfig {
                max_retries: 3,
                retry_timeout: Duration::MAX,
                ..RetryConfig::default()
            };
            let builder = GoogleCloudStorageBuilder::from_env()
                .with_bucket_name(bucket)
                .with_config(GoogleConfigKey::Client(ClientConfigKey::Timeout), REQUEST)
                .with_config(
                    GoogleConfigKey::Client(ClientConfigKey::ReadTimeout),
                    SILENT,
                )
                .with_retry(retry);
            let builder = match identity {
                Some(identity) => builder.with_credentials(Arc::new(Exchange::new(identity))),
                None => builder,
            };
            let bucket = builder.build().map_err(failed)?;
            return Ok(Storage {
                address: address.to_owned(),
                objects: match folder {
                    "" => Arc::new(bucket),
                    folder => Arc::new(PrefixStore::new(bucket, folder)),
                },
                folder: None,
                clock: Arc::default(),
            });
        }
        let folder = address.strip_prefix("file://").map(PathBuf::from);
        let folder = folder.filter(|folder| folder.is_absolute());
        let folder = folder.ok_or_else(|| Unaddressed::Scheme(address.to_owned()))?;
        make(&folder).map_err(|source| Unaddressed::Folder {
            address: address.to_owned(),
            source,
        })?;
        let objects = LocalFileSystem::new_with_prefix(&folder).map_err(failed)?;
        Ok(Storage {
            address: address.to_owned(),
            objects: Arc::new(objects.with_fsync(true)),
            folder: Some(folder),
            clock: Arc::default(),
        })
    }

    /// Returns the storage whose objects are in `objects`, which is as a bucket, named `address`.
    pub fn of(address: &str, objects: Arc<dyn ObjectStore>) -> Storage {
        Storage {
            address: address.to_owned(),
            objects,
            folder: None,
            clock: Arc::default(),
        }
    }

    /// Returns the storage at `address` whose objects are in `objects`, as [`Storage::of`] does, on the same
    /// host as this one: they have one clock.
    pub fn beside(&self, address: &str, objects: Arc<dyn ObjectStore>) -> Storage {
        Storage {
            clock: Arc::clone(&self.clock),
            ..Storage::of(address, objects)
        }
    }

    /// Returns whether an object can be replaced on the condition that it is still the one that was
    /// read (`If-Match`), as a bucket's can.
    pub(crate) fn is_conditional(&self) -> bool {
        self.folder.is_none()
    }

    /// Makes the folders `names` in `at`, where the storage is a folder: a write syncs the folder that
    /// it writes to, and that folder's own name only if it makes it.
    pub(crate) fn make(&self, at: &Location, names: &[&str]) -> io::Result<()> {
        let Some(folder) = &self.folder else {
            return Ok(());
        };
        let mut folder = folder.clone();
        for part in at.parts() {
            folder.push(part.as_ref());
            make(&folder)?;
        }
        names.iter().try_for_each(|name| make(&folder.join(name)))
    }

    /// Returns the storage's address.
    pub(crate) fn address(&self) -> &str {
        &self.address
    }

    /// Returns the names of the objects in `folder` and below it.
    pub(crate) async fn list(&self, folder: &Location) -> object_store::Result<Vec<Location>> {
        let listed = self.objects.list(Some(folder));
        listed.map_ok(|object| object.location).try_collect().await
    }

    /// Returns the bytes of the object `at`, or `None` if there is none.
    pub(crate) async fn read(&self, at: &Location) -> object_store::Result<Option<bytes::Bytes>> {
        match self.objects.get(at).await {
            Ok(object) => Ok(Some(object.bytes().await?)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Returns why the storage takes no object, or `None` if it takes one.
    pub(crate) async fn refusal(&self) -> Option<Error> {
        let probe = Location::from_iter([FILES, "staging", "probe"]);
        let put = self.objects.put(&probe, "".into());
        match tokio::time::timeout(PROBE, put).await {
            Ok(put) => put.err().map(Error::Storage),
            Err(_) => Some(Error::Unanswered),
        }
    }
}

/// Makes `folder` if it is absent, and syncs its name.
fn make(folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let within = folder.parent().unwrap_or(folder);
    fs::File::open(within)?.sync_all()
}

/// Access to a bucket by workload identity federation: a token of the database's own, exchanged at
/// Google for one that Cloud Storage takes, which lasts an hour.
#[derive(Debug)]
struct Exchange {
    identity: Identity,
    client: reqwest::Client,
    access: Mutex<Option<(Arc<GcpCredential>, Instant)>>,
}

#[derive(Deserialize)]
struct Access {
    access_token: String,
    /// In seconds.
    expires_in: u64,
}

impl Exchange {
    fn new(identity: Identity) -> Exchange {
        Exchange {
            identity,
            client: reqwest::Client::new(),
            access: Mutex::new(None),
        }
    }

    async fn exchanged(&self) -> Result<Access, Box<dyn std::error::Error + Send + Sync>> {
        let form = [
            ("audience", self.identity.audience.as_str()),
            (
                "grant_type",
                "urn:ietf:params:oauth:grant-type:token-exchange",
            ),
            (
                "requested_token_type",
                "urn:ietf:params:oauth:token-type:access_token",
            ),
            (
                "scope",
                "https://www.googleapis.com/auth/devstorage.read_write",
            ),
            ("subject_token_type", "urn:ietf:params:oauth:token-type:jwt"),
            ("subject_token", &(self.identity.token)()?),
        ];
        let answer = self
            .client
            .post(EXCHANGE)
            .form(&form)
            .timeout(EXCHANGED)
            .send()
            .await?;
        let status = answer.status();
        let body = answer.bytes().await?;
        if !status.is_success() {
            let said = String::from_utf8_lossy(&body);
            return Err(format!("Google refuses the database's token: {status}: {said}").into());
        }
        Ok(serde_json::from_slice(&body)?)
    }
}

impl CredentialProvider for Exchange {
    type Credential = GcpCredential;

    fn get_credential<'a, 'b>(&'a self) -> BoxFuture<'b, object_store::Result<Arc<GcpCredential>>>
    where
        'a: 'b,
        Self: 'b,
    {
        Box::pin(async move {
            let mut held = self.access.lock().await;
            if let Some((access, until)) = &*held
                && Instant::now() < *until
            {
                return Ok(Arc::clone(access));
            }
            let access = self.exchanged().await;
            let access = access.map_err(|source| object_store::Error::Generic {
                store: "gs",
                source,
            })?;
            let until =
                Instant::now() + Duration::from_secs(access.expires_in).saturating_sub(EARLY);
            let credential = Arc::new(GcpCredential {
                bearer: access.access_token,
            });
            *held = Some((Arc::clone(&credential), until));
            Ok(credential)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;
    use crate::guarantees::identity;

    /// Deletes what tests that were ended left in the bucket, and says what else is in it.
    #[tokio::test]
    #[ignore = "it asks the bucket that `STORAGE` names"]
    async fn a_bucket_is_left_empty() {
        let address = std::env::var("STORAGE").expect("the bucket's address");
        let storage = Storage::open(&address, identity()).expect("the storage's address");
        let every = Location::default();
        let left = storage.list(&every).await.expect("listed");
        let tests = left.iter().filter(|at| at.as_ref().starts_with("test-"));
        let tests = Vec::from_iter(tests);
        eprintln!("{} objects, {} of tests", left.len(), tests.len());
        for at in tests {
            storage.objects.delete(at).await.expect("deleted");
        }
        assert_eq!(storage.list(&every).await.expect("listed"), []);

        // A file of which only parts came is in no listing of objects.
        let Some(identity) = identity() else { return };
        let access = Exchange::new(identity).get_credential().await;
        let bucket = address.trim_start_matches("gs://");
        let uploads = format!("https://storage.googleapis.com/{bucket}?uploads");
        let uploads = reqwest::Client::new().get(uploads);
        let uploads = uploads.bearer_auth(&access.expect("access").bearer);
        let uploads = uploads
            .send()
            .await
            .and_then(reqwest::Response::error_for_status);
        let uploads = uploads.expect("answered").text().await.expect("listed");
        assert!(uploads.contains("<ListMultipartUploadsResult"), "{uploads}");
        assert!(!uploads.contains("<Upload>"), "{uploads}");
    }

    #[test]
    fn a_folder_syncs_what_is_written_to_it() {
        let folder = tempfile::tempdir().expect("a folder");
        let address = format!("file://{}", folder.path().display());
        let storage = Storage::open(&address, None).expect("a folder");
        assert!(format!("{:?}", storage.objects).contains("fsync: true"));
    }

    #[test]
    fn an_address_is_of_a_bucket_or_an_absolute_folder() {
        for address in ["s3://bucket", "/srv/locket", "file://srv/locket", ""] {
            let opened = Storage::open(address, None);
            assert_matches!(opened, Err(Unaddressed::Scheme(_)), "{address}");
        }
    }
}
