//! A bucket as one process sees it.

use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, SystemTime},
};

use futures::{
    FutureExt as _, StreamExt as _, TryStreamExt as _,
    future::BoxFuture,
    stream::{self, BoxStream},
};
use object_store::{
    CopyOptions, Error, GetOptions, GetResult, GetResultPayload, ListResult, MultipartUpload,
    ObjectMeta, ObjectStore, ObjectStoreExt as _, PutMultipartOptions, PutOptions, PutPayload,
    PutResult, Result, memory::InMemory, path::Path,
};
use rand::{RngExt as _, SeedableRng as _, rngs::SmallRng};
use tokio::{
    sync::{Notify, SetOnce, watch},
    time::{Instant, sleep},
};

pub(crate) const DAY: Duration = Duration::from_hours(24);

/// The objects, and the clock of the storage.
#[derive(Debug)]
pub(crate) struct Objects {
    memory: InMemory,
    /// The time of the storage at an instant, which can be earlier or later than that of the host.
    clock: Mutex<(SystemTime, Instant)>,
    /// The time at which each object was stored last.
    stored: Mutex<HashMap<Path, SystemTime>>,
    /// The requests that arrived after their process had ended or given them up.
    pub(crate) late: [AtomicU32; 4],
    /// The names of the files of compactions that a process has begun to store.
    pub(crate) compacted: Mutex<BTreeSet<u64>>,
}

/// The kind of a request in [`Objects::late`].
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Late {
    Write,
    Part,
    DeleteFile,
    DeleteBlob,
}

impl Default for Objects {
    fn default() -> Self {
        Self::new(SystemTime::now())
    }
}

impl Objects {
    pub(crate) fn new(time: SystemTime) -> Self {
        Self {
            memory: InMemory::new(),
            clock: Mutex::new((time, Instant::now())),
            stored: Mutex::default(),
            late: Default::default(),
            compacted: Mutex::default(),
        }
    }

    /// Returns a copy that no process has opened.
    pub(crate) fn fork(&self) -> Self {
        let stored = Mutex::new(self.stored.lock().unwrap().clone());
        Self { memory: self.memory.fork(), stored, ..Self::new(self.now()) }
    }

    /// Returns the time of the storage.
    pub(crate) fn now(&self) -> SystemTime {
        let (time, instant) = *self.clock.lock().unwrap();
        time + instant.elapsed()
    }

    /// Lets time pass that no process observes.
    pub(crate) fn skip(&self, time: Duration) {
        self.clock.lock().unwrap().0 += time;
    }

    fn date(&self, object: &mut ObjectMeta) {
        let stored = self.stored.lock().unwrap().get(&object.location).copied();
        object.last_modified = stored.unwrap_or_else(|| self.now()).into();
    }
}

/// The access of one process to the objects. Each request takes a random time.
#[derive(Clone, Debug)]
pub(crate) struct Bucket {
    pub(crate) objects: Arc<Objects>,
    /// The time of a request in milliseconds.
    pub(crate) delay: Range<u64>,
    pub(crate) rng: Arc<Mutex<SmallRng>>,
    /// Whether requests that write fail now and then, or arrive late.
    pub(crate) has_faults: bool,
    /// Whether every write fails.
    pub(crate) is_down: Arc<AtomicBool>,
    /// Whether the contents of blobs end early, without an error.
    pub(crate) is_cut: Arc<AtomicBool>,
    /// Set when the process is killed. It receives no answer after that.
    pub(crate) killed: Arc<SetOnce<()>>,
    /// Whether the process is suspended. No request is sent meanwhile.
    pub(crate) suspended: watch::Sender<bool>,
    /// Notified when the process learns that a file that it creates exists.
    pub(crate) exists: Arc<Notify>,
}

impl Bucket {
    pub(crate) fn new(objects: &Arc<Objects>, delay: Range<u64>, seed: u64) -> Self {
        Self {
            objects: Arc::clone(objects),
            has_faults: delay.start > 0,
            is_down: Arc::default(),
            is_cut: Arc::default(),
            delay,
            rng: Arc::new(Mutex::new(SmallRng::seed_from_u64(seed))),
            killed: Arc::default(),
            suspended: watch::Sender::new(false),
            exists: Arc::default(),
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

    /// Performs a request that writes. It also arrives if the process is killed. Of a hundred
    /// requests, five fail, the answers of five are lost, and five arrive after they were given up, and
    /// of the files of compactions, which are few, forty. Of the deletions of files, which are repeated
    /// together, a quarter as many, and one takes up to 20 s, in which the log is written.
    async fn write<T: Send + 'static>(
        &self,
        kind: Late,
        write: BoxFuture<'static, Result<T>>,
    ) -> Result<T> {
        let error = Error::Generic { store: "bucket", source: "503".into() };
        let (chance, late) = {
            let mut rng = self.rng.lock().unwrap();
            let requests = if kind == Late::DeleteFile { 400 } else { 100 };
            (rng.random_range(0..requests), rng.random_range(0..20_000))
        };
        let chance = if self.has_faults { chance } else { 100 };
        if chance < 5 || self.is_down.load(Relaxed) {
            return self.request(async { Err(error) }).await;
        }
        let bucket = Self { killed: Arc::default(), ..self.clone() };
        let is_late = (10..if kind == Late::Part { 50 } else { 15 }).contains(&chance);
        let is_slow = kind == Late::DeleteFile && (15..19).contains(&chance);
        let killed = self.killed.clone();
        let arrival = tokio::spawn(async move {
            if is_late || is_slow {
                sleep(Duration::from_millis(late)).await;
            }
            let count = async {
                if is_late || killed.initialized() {
                    bucket.objects.late[kind as usize].fetch_add(1, Relaxed);
                }
                write.await
            };
            bucket.request(count).await
        });
        if is_late {
            return self.request(async { Err(error) }).await;
        }
        let answer = tokio::select! {
            biased;
            () = self.killed.wait() => std::future::pending().await,
            answer = arrival => answer.unwrap(),
        };
        if chance < 10 { answer.and(Err(error)) } else { answer }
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
        let is_part =
            at.as_ref().starts_with("log/") && options.mode != object_store::PutMode::Create;
        if is_part {
            let name = at.filename().unwrap().parse().unwrap();
            self.objects.compacted.lock().unwrap().insert(name);
        }
        let (objects, at) = (Arc::clone(&self.objects), at.clone());
        let put = async move {
            let result = objects.memory.put_opts(&at, body, options).await?;
            let now = objects.now();
            objects.stored.lock().unwrap().insert(at, now);
            Ok(result)
        };
        let result = self.write(if is_part { Late::Part } else { Late::Write }, put.boxed()).await;
        if matches!(result, Err(Error::AlreadyExists { .. })) {
            self.exists.notify_waiters();
        }
        result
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
        if self.is_cut.load(Relaxed) && at.as_ref().starts_with("blob/") {
            result.payload = GetResultPayload::Stream(stream::empty().boxed());
        }
        Ok(result)
    }

    fn delete_stream(
        &self,
        all: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        let bucket = self.clone();
        let deleted = all.map(move |path| {
            let bucket = bucket.clone();
            async move {
                let path = path?;
                let is_file = path.as_ref().starts_with("log/");
                let (objects, deleted) = (Arc::clone(&bucket.objects), path.clone());
                let delete = async move { objects.memory.delete(&deleted).await };
                let kind = if is_file { Late::DeleteFile } else { Late::DeleteBlob };
                bucket.write(kind, delete.boxed()).await?;
                Ok(path)
            }
        });
        deleted.buffered(10).boxed()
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
