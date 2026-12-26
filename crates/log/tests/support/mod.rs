//! A bucket as one process sees it.

use std::{
    collections::HashMap,
    fmt,
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::Duration,
};

use futures::{StreamExt as _, TryStreamExt as _, stream::BoxStream};
use object_store::{
    CopyOptions, Error, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, memory::InMemory,
    path::Path,
};
use rand::{RngExt as _, SeedableRng as _, rngs::SmallRng};
use tokio::{
    sync::{SetOnce, watch},
    time::sleep,
};

const MONTH: Duration = Duration::from_hours(31 * 24);

/// The objects, and the time of the storage in months.
#[derive(Debug, Default)]
pub(crate) struct Objects {
    memory: InMemory,
    month: AtomicU32,
    created: Mutex<HashMap<Path, u32>>,
}

impl Objects {
    /// Lets 31 days pass.
    pub(crate) fn pass_a_month(&self) {
        self.month.fetch_add(1, Relaxed);
    }

    /// Returns the age of an object in months, also if it was deleted.
    pub(crate) fn age(&self, path: &Path) -> u32 {
        self.month.load(Relaxed) - self.created(path)
    }

    /// Returns the month in which an object was created.
    fn created(&self, path: &Path) -> u32 {
        self.created.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    /// Changes the time of an object to that of the storage, whose first month is 100 months ago. The
    /// clock of the log host is later, so no event expires.
    fn date(&self, object: &mut ObjectMeta) {
        object.last_modified -= MONTH * (100 - self.created(&object.location));
    }
}

/// The access of one process to the objects. Each request takes a random time.
#[derive(Clone, Debug)]
pub(crate) struct Bucket {
    pub(crate) objects: Arc<Objects>,
    /// The time of a request in milliseconds.
    pub(crate) delay: Range<u64>,
    pub(crate) rng: Arc<Mutex<SmallRng>>,
    /// Whether writes fail now and then.
    pub(crate) has_faults: bool,
    /// Whether every write fails.
    pub(crate) is_down: Arc<AtomicBool>,
    /// Set when the process is killed. No request completes after it.
    pub(crate) killed: Arc<SetOnce<()>>,
    /// Whether the process is suspended. No request completes meanwhile.
    pub(crate) suspended: watch::Sender<bool>,
}

impl Bucket {
    pub(crate) fn new(objects: &Arc<Objects>, delay: Range<u64>, seed: u64) -> Self {
        Self {
            objects: Arc::clone(objects),
            has_faults: delay.start > 0,
            is_down: Arc::default(),
            delay,
            rng: Arc::new(Mutex::new(SmallRng::seed_from_u64(seed))),
            killed: Arc::default(),
            suspended: watch::Sender::new(false),
        }
    }

    /// Performs `request` in the middle of its time.
    async fn request<T>(&self, request: impl Future<Output = T>) -> T {
        let delay = self.rng.lock().unwrap().random_range(self.delay.clone());
        let half = Duration::from_micros(delay * 500);
        tokio::select! {
            biased;
            () = self.killed.wait() => std::future::pending().await,
            response = async {
                sleep(half).await;
                self.suspended.subscribe().wait_for(|it| !it).await.unwrap();
                let response = request.await;
                sleep(half).await;
                response
            } => response,
        }
    }

    /// Performs a write. One in twenty fails, and the answer to one in twenty is lost.
    async fn write<T>(&self, write: impl Future<Output = Result<T>>) -> Result<T> {
        let chance = self.rng.lock().unwrap().random_range(0..20);
        let error = Error::Generic { store: "bucket", source: "503".into() };
        match chance {
            _ if self.is_down.load(Relaxed) => self.request(async { Err(error) }).await,
            0 if self.has_faults => self.request(async { Err(error) }).await,
            1 if self.has_faults => self.request(write).await.and(Err(error)),
            _ => self.request(write).await,
        }
    }
}

impl fmt::Display for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bucket")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Bucket {
    async fn put_opts(
        &self,
        at: &Path,
        body: PutPayload,
        options: PutOptions,
    ) -> Result<PutResult> {
        let put = async {
            let result = self.objects.memory.put_opts(at, body, options).await?;
            let month = self.objects.month.load(Relaxed);
            self.objects.created.lock().unwrap().insert(at.clone(), month);
            Ok(result)
        };
        self.write(put).await
    }

    async fn put_multipart_opts(
        &self,
        at: &Path,
        options: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.request(self.objects.memory.put_multipart_opts(at, options)).await
    }

    async fn get_opts(&self, at: &Path, options: GetOptions) -> Result<GetResult> {
        let mut result = self.request(self.objects.memory.get_opts(at, options)).await?;
        self.objects.date(&mut result.meta);
        Ok(result)
    }

    fn delete_stream(
        &self,
        all: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        self.objects.memory.delete_stream(all)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let objects = Arc::clone(&self.objects);
        let list = objects.memory.list(prefix).map_ok(move |mut object| {
            objects.date(&mut object);
            object
        });
        list.boxed()
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.request(self.objects.memory.list_with_delimiter(prefix)).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.request(self.objects.memory.copy_opts(from, to, options)).await
    }
}
