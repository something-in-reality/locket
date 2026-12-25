//! Where the locket's data is: one address, of a bucket or of a folder.
//!
//! | Below the address | |
//! |---|---|
//! | `log/<locket>/` | the events ([`store`](crate::store)) |
//! | `files/<locket>/<id>` | the files of events ([`files`](crate::files)) |
//! | `backup/<host>/` | the backups of each host, which the database never opens |
//!
//! What a write returned for is there after a power cut: a bucket promises that, and a folder is
//! synced, the file and then its directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{fmt, fs, io};

use futures::TryStreamExt as _;
use object_store::gcp::{GoogleCloudStorage, GoogleCloudStorageBuilder, GoogleConfigKey};
use object_store::local::LocalFileSystem;
use object_store::path::Path as Location;
use object_store::prefix::PrefixStore;
use object_store::{ClientConfigKey, ObjectStore, PutMode, RetryConfig};
use schema::identity::{Id, Locket};
use serde::de::IgnoredAny;
use slatedb_common::clock::DefaultSystemClock;

use crate::error::Error;

/// The folder of the events.
pub(crate) const LOG: &str = "log";

/// The folder of the files of events.
pub(crate) const FILES: &str = "files";

/// How long a request to a bucket takes at most: that of a large file goes on while its bytes come.
const REQUEST: &str = "1 day";

/// How long a bucket may send nothing. While it is sent a part of 10 MiB it sends nothing, so this is
/// how long that has. A connection that is gone ends sooner: reqwest has Linux end one whose bytes are
/// not acknowledged for 30 seconds (`TCP_USER_TIMEOUT`), and an idle one after a minute (keepalive).
const SILENT: &str = "5 minutes";

/// Why an address names no storage.
#[derive(Debug, thiserror::Error)]
pub enum Unaddressed {
    #[error("the storage `{0}` is neither `gs://<bucket>` nor `file:///<folder>`")]
    Scheme(String),
    #[error("the storage `{0}` is a bucket, and no key of it is given")]
    Keyless(String),
    #[error("the key of the storage `{0}` is not a service account's, in JSON")]
    Key(String),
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
    /// Returns the storage at `address`: a bucket, `gs://<bucket>`, which `key` opens, the JSON key of a service
    /// account; or a folder, `file:///<folder>`, made if absent.
    pub fn open(address: &str, key: Option<&[u8]>) -> Result<Storage, Unaddressed> {
        let failed = |source| Unaddressed::Store {
            address: address.to_owned(),
            source,
        };
        if let Some(bucket) = address.strip_prefix("gs://") {
            let (bucket, folder) = bucket.split_once('/').unwrap_or((bucket, ""));
            let key = key.ok_or_else(|| Unaddressed::Keyless(address.to_owned()))?;
            // An error of what is no object would show it.
            serde_json::from_slice::<BTreeMap<String, IgnoredAny>>(key)
                .map_err(|_| Unaddressed::Key(address.to_owned()))?;
            let bucket = google(bucket, key).map_err(failed)?;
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

    /// Returns the names of the objects in `folder` and below it.
    pub(crate) async fn list(&self, folder: &Location) -> object_store::Result<Vec<Location>> {
        let listed = self.objects.list(Some(folder));
        listed.map_ok(|object| object.location).try_collect().await
    }

    /// Checks that the storage refuses to create an object that is there. That is what keeps a process
    /// that had the log of `locket` from writing to it once another has.
    pub(crate) async fn creates_once(&self, locket: Id<Locket>) -> Result<(), Error> {
        let at = Location::from_iter([LOG.to_owned(), locket.to_string(), "created".to_owned()]);
        for _ in 0..2 {
            let created = self
                .objects
                .put_opts(&at, "".into(), PutMode::Create.into());
            match created.await {
                Err(object_store::Error::AlreadyExists { .. }) => return Ok(()),
                created => created?,
            };
        }
        Err(Error::Unconditional)
    }
}

/// Makes `folder` if it is absent, and syncs its name.
fn make(folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let within = folder.parent().unwrap_or(folder);
    fs::File::open(within)?.sync_all()
}

/// Returns the bucket `bucket` of Cloud Storage, which `key` opens.
fn google(bucket: &str, key: &[u8]) -> object_store::Result<GoogleCloudStorage> {
    // Whoever asks knows best how long to go on, so an error is told after a few attempts, however long each of
    // them took.
    let retry = RetryConfig {
        max_retries: 3,
        retry_timeout: Duration::MAX,
        ..RetryConfig::default()
    };
    GoogleCloudStorageBuilder::new()
        .with_bucket_name(bucket)
        .with_service_account_key(String::from_utf8_lossy(key))
        .with_config(GoogleConfigKey::Client(ClientConfigKey::Timeout), REQUEST)
        .with_config(
            GoogleConfigKey::Client(ClientConfigKey::ReadTimeout),
            SILENT,
        )
        .with_retry(retry)
        .build()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;
    use crate::guarantees::key;

    /// Deletes what tests that were ended left in the bucket, and says what else is in it.
    #[tokio::test]
    #[ignore = "it asks the bucket that `STORAGE` names"]
    async fn a_bucket_is_left_empty() {
        let address = std::env::var("STORAGE").expect("the bucket's address");
        let storage = Storage::open(&address, key().as_deref()).expect("the storage's address");
        let every = Location::default();
        let left = storage.list(&every).await.expect("listed");
        let tests = left.iter().filter(|at| at.as_ref().starts_with("test-"));
        let tests = Vec::from_iter(tests);
        eprintln!("{} objects, {} of tests", left.len(), tests.len());
        for at in tests {
            let deleted = object_store::ObjectStoreExt::delete(&storage.objects, at);
            deleted.await.expect("deleted");
        }
        assert_eq!(storage.list(&every).await.expect("listed"), []);

        // A file of which only parts came is in no listing of objects.
        let Some(key) = key() else { return };
        let bucket = address.trim_start_matches("gs://");
        let google = google(bucket, &key).expect("a bucket");
        let access = google.credentials().get_credential().await;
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
    fn a_bucket_is_opened_by_a_key_alone_which_no_error_shows() {
        let opened = |key| Storage::open("gs://home", key);
        assert_matches!(opened(None), Err(Unaddressed::Keyless(_)));
        for wrong in ["", "\"secret\"", "[\"secret\"]"] {
            assert_matches!(opened(Some(wrong.as_bytes())), Err(Unaddressed::Key(_)));
        }
        let error = opened(Some(br#"{ "private_key": "secret" }"#)).expect_err("a part of a key");
        assert!(!format!("{error:?}").contains("secret"), "{error:?}");
    }

    #[test]
    fn an_address_is_of_a_bucket_or_an_absolute_folder() {
        for address in ["s3://bucket", "/srv/locket", "file://srv/locket", ""] {
            let opened = Storage::open(address, None);
            assert_matches!(opened, Err(Unaddressed::Scheme(_)), "{address}");
        }
    }
}
