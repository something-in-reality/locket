//! Tests the log in a bucket of Google Cloud Storage, which the program creates and deletes.
//!
//! It reads the JSON key of a service account from the standard input, and prints no part of it. The
//! account needs the role `roles/storage.admin` in its project.
//!
//! ```text
//! cargo test -p locket-log --test bucket < key.json
//! ```
//!
//! A key with `gcs_base_url` and `disable_oauth` selects an emulator.

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

use std::{
    collections::BTreeSet,
    error::Error,
    io::Read as _,
    panic::AssertUnwindSafe,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::Duration,
};

use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _, future::join_all, stream};
use locket_core::{
    Author, Batch, Digest, Event, Key, Log, Outcome, Position, Record, Switched, contract,
};
use locket_log::{Local, Store, storage};
use object_store::{ObjectStore, ObjectStoreExt as _, gcp::GoogleCloudStorageBuilder};
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::AsyncReadExt as _,
    runtime::Runtime,
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep, timeout},
};

type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

const LOCATION: &str = "australia-southeast1";

/// The time after which the tests are ended.
const LIMIT: Duration = Duration::from_mins(8);

/// A bucket, and the account that has it.
#[derive(Clone)]
struct Trial {
    key: Arc<str>,
    account: Arc<Value>,
    bucket: Arc<str>,
}

fn main() -> ExitCode {
    let mut key = String::new();
    let read = std::io::stdin().read_to_string(&mut key).is_ok();
    // The error of the parser can contain a part of the key.
    let Some(account) = read.then(|| serde_json::from_str::<Value>(&key).ok()).flatten() else {
        eprintln!("the standard input is not the JSON key of a service account");
        return ExitCode::FAILURE;
    };
    let bucket = format!("locket-trial-{:016x}", rand::random::<u64>());
    let trial = Trial { key: key.into(), account: Arc::new(account), bucket: bucket.into() };
    let hidden = trial.clone();
    std::panic::set_hook(Box::new(move |panic| hidden.print(&format!("  {panic}"))));

    println!("bucket {}", trial.bucket);
    let runtime = Runtime::new().unwrap();
    let result = runtime.block_on(async {
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = trial.run() => result,
            () = sleep(LIMIT) => Err("the time is over".into()),
            _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
            _ = terminate.recv() => Err("interrupted".into()),
        }
    });
    // No process of the log writes to the bucket after this.
    runtime.shutdown_timeout(Duration::from_secs(5));
    let removed = Runtime::new().unwrap().block_on(trial.remove());
    for error in [&result, &removed].into_iter().filter_map(|result| result.as_ref().err()) {
        trial.print(&format!("FAILED: {}", describe(&**error)));
    }
    if removed.is_err() {
        println!("delete it by hand: gcloud storage rm --recursive gs://{}", trial.bucket);
    }
    if result.is_ok() && removed.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

impl Trial {
    /// Prints a text without the secrets of the key.
    fn print(&self, text: &str) {
        let secrets = ["private_key", "private_key_id"].map(|name| self.account[name].as_str());
        let lines = secrets.into_iter().flatten().flat_map(str::lines).filter(|it| it.len() > 8);
        println!("{}", lines.fold(text.to_owned(), |text, secret| text.replace(secret, "…")));
    }

    /// Sends a request to the JSON API, and returns the status and the body of the response.
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, String)> {
        let base = self.account["gcs_base_url"].as_str();
        let url = format!("{}/storage/v1/{path}", base.unwrap_or("https://storage.googleapis.com"));
        let account = GoogleCloudStorageBuilder::new()
            .with_service_account_key(&*self.key)
            .with_bucket_name(&*self.bucket)
            .build()?;
        let token =
            account.credentials().get_credential().await.map_err(|_| "Google gives no token")?;
        let request = Client::new().request(method, url).bearer_auth(&token.bearer);
        // Google resets the connection of a `GET` with a body.
        let request = match body {
            Some(body) => request.header("Content-Type", "application/json").body(body.to_string()),
            None => request,
        };
        let response = request.timeout(Duration::from_secs(30)).send().await?;
        Ok((response.status(), response.text().await?))
    }

    async fn create(&self) -> Result<()> {
        let project = self.account["project_id"].as_str().ok_or("the key has no `project_id`")?;
        let bucket = json!({
            "name": &*self.bucket,
            "location": LOCATION,
            "iamConfiguration": {
                "uniformBucketLevelAccess": { "enabled": true },
                "publicAccessPrevention": "enforced",
            },
            "softDeletePolicy": { "retentionDurationSeconds": 0 },
            // If this program is killed.
            "lifecycle": { "rule": [
                { "action": { "type": "Delete" }, "condition": { "age": 1 } },
                { "action": { "type": "AbortIncompleteMultipartUpload" }, "condition": { "age": 1 } },
            ] },
        });
        let (status, text) =
            self.request(Method::POST, &format!("b?project={project}"), Some(bucket)).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("create the bucket: {status}: {text}").into())
        }
    }

    /// Deletes the objects and the bucket, and checks that the bucket is gone.
    async fn remove(&self) -> Result<()> {
        let mut last = String::new();
        for _ in 0..5 {
            match self.try_remove().await {
                Ok(None) => {
                    println!("the bucket is deleted");
                    return Ok(());
                }
                Ok(Some(response)) => last = response,
                Err(error) => last = describe(&*error),
            }
            self.print(&format!("the bucket is not deleted yet: {last}"));
            sleep(Duration::from_secs(2)).await;
        }
        Err(format!("the bucket still exists: {last}").into())
    }

    /// Requests the deletion of the bucket, and returns the response, or `None` if it is gone.
    async fn try_remove(&self) -> Result<Option<String>> {
        let path = format!("b/{}", self.bucket);
        if self.request(Method::GET, &path, None).await?.0 == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let objects = storage(&format!("gs://{}", self.bucket), Some(&self.key))?;
        let all: Vec<_> = objects.list(None).try_collect().await?;
        let deletions = stream::iter(&all).map(|object| objects.delete(&object.location));
        let deleted = deletions.buffer_unordered(32).filter(|it| std::future::ready(it.is_ok()));
        println!("{} of {} objects are deleted", deleted.count().await, all.len());
        let (status, text) = self.request(Method::DELETE, &path, None).await?;
        if status.is_success() {
            let status = self.request(Method::GET, &path, None).await?.0;
            return Ok((status != StatusCode::NOT_FOUND).then(|| status.to_string()));
        }
        Ok(Some(format!("{status}: {text}")))
    }

    async fn run(&self) -> Result<()> {
        self.create().await?;
        let results = [
            test("contract", contract(self)).await,
            test("takeover", takeover(self)).await,
            test("compaction", compaction(self)).await,
            test("blob", blob(self)).await,
            test("latency", latency(self)).await,
        ];
        let failures = results.iter().filter(|is_ok| !**is_ok).count();
        if failures == 0 { Ok(()) } else { Err(format!("{failures} tests have failed").into()) }
    }

    fn storage(&self, name: &str) -> Arc<dyn ObjectStore> {
        storage(&format!("gs://{}/locket/{name}", self.bucket), Some(&self.key)).unwrap()
    }

    async fn open(&self, name: &str) -> (Store, Local) {
        let store = Store::open(self.storage(name)).await.unwrap();
        let log = store.log(Author::Locket);
        (store, log)
    }
}

/// Returns the text of an error and of its sources.
fn describe(error: &(dyn Error + 'static)) -> String {
    let source = error.source().map(|source| format!(": {}", describe(source)));
    format!("{error}{}", source.unwrap_or_default())
}

/// Runs a test, prints its result, and returns whether it has passed.
async fn test(name: &str, test: impl Future<Output = String>) -> bool {
    let start = Instant::now();
    let result = AssertUnwindSafe(test).catch_unwind().await;
    let word = if result.is_ok() { "ok" } else { "FAILED" };
    let details = result.as_deref().unwrap_or_default();
    println!("{name:<10} {word:<7} {:>5.1} s  {details}", start.elapsed().as_secs_f64());
    result.is_ok()
}

/// A value of any size.
#[derive(Serialize, Deserialize)]
struct Text(Vec<u8>);

impl Record for Text {
    const TYPE: &'static str = "text@1";
}

fn batch(after: Position, id: &str, number: u64) -> Batch {
    let mut batch = Batch::after(after);
    batch.publish(id, Some(&Switched { number, outcome: Outcome::Switched }));
    batch
}

async fn events(log: &impl Log) -> Vec<Event> {
    let end = log.read(&[], None).await.position;
    let (mut events, mut after) = (Vec::new(), Position::default());
    while after < end {
        let page = log.read(&[Key::ALL], Some(after)).await;
        events.extend(page.events);
        after = page.position;
    }
    events
}

async fn contract(trial: &Trial) -> String {
    let count = AtomicU32::new(0);
    contract::test(async || {
        trial.open(&format!("contract-{}", count.fetch_add(1, Relaxed))).await.1
    })
    .await;
    String::new()
}

async fn takeover(trial: &Trial) -> String {
    let (first, old) = trial.open("takeover").await;
    let position = old.append(batch(0.into(), "a", 1)).await.unwrap();
    let start = Instant::now();
    let (_second, new) = trial.open("takeover").await;
    let opened = start.elapsed();
    let position = new.append(batch(position, "b", 2)).await.unwrap();
    let late = timeout(Duration::from_secs(20), old.append(batch(position, "c", 3))).await;
    assert!(late.is_err(), "the replaced process confirms an event");
    let reason = timeout(Duration::from_secs(1), first.closed()).await.unwrap().to_string();
    let keys: Vec<_> = events(&new).await.iter().map(|event| event.key.id()).collect();
    assert_eq!(keys, ["a", "b"]);
    format!("opened in {opened:.0?}; the first process: {reason}")
}

async fn compaction(trial: &Trial) -> String {
    let files = trial.storage("compaction");
    let names = async || {
        let files: Vec<_> = files.list(Some(&"log".into())).try_collect().await.unwrap();
        files.into_iter().map(|file| file.location).collect::<BTreeSet<_>>()
    };
    let (_store, log) = trial.open("compaction").await;
    let appends = (0..80).map(async |number| {
        let mut batch = Batch::after(Position::default());
        let mut contents = vec![0; 1_000_000];
        blake3::Hasher::new().update(&[number]).finalize_xof().fill(&mut contents);
        batch.publish(number, Some(&Text(contents)));
        log.append(batch).await.unwrap();
    });
    join_all(appends).await;
    // The files of the opening and of the compaction, and those of writes that followed it.
    let start = Instant::now();
    while names().await.len() > 5 {
        assert!(start.elapsed() < Duration::from_secs(60), "there is no compaction");
        sleep(Duration::from_millis(500)).await;
    }
    let expected = events(&log).await;
    assert_eq!(expected.len(), 80);
    let (_store, log) = trial.open("compaction").await;
    assert!(events(&log).await == expected, "the events differ after the compaction");
    format!("80 events of 1 MB in {} files", names().await.len())
}

async fn blob(trial: &Trial) -> String {
    let (_store, log) = trial.open("blob").await;
    let mut contents = vec![0; 100_000_000];
    blake3::Hasher::new().finalize_xof().fill(&mut contents);
    let start = Instant::now();
    let digest = log.store(&contents[..]).await.unwrap();
    let stored = start.elapsed();
    assert_eq!(digest, Digest::from(blake3::hash(&contents)));
    let (start, mut loaded) = (Instant::now(), Vec::new());
    let file = log.load(digest, 0).await.unwrap();
    std::pin::pin!(file).read_to_end(&mut loaded).await.unwrap();
    assert!(loaded == contents, "the contents differ");
    format!("100 MB stored in {stored:.1?}, loaded in {:.1?}", start.elapsed())
}

/// Returns the median and the 99th percentile.
fn percentiles(mut times: Vec<Duration>) -> String {
    times.sort();
    format!("p50 {:.0?}, p99 {:.0?}", times[times.len() / 2], times[times.len() * 99 / 100])
}

async fn latency(trial: &Trial) -> String {
    let (_store, log) = trial.open("latency").await;
    let append_for = async |id: &str, time: Duration| {
        let (start, mut times) = (Instant::now(), Vec::new());
        let mut position = log.read(&[], None).await.position;
        while start.elapsed() < time {
            let append = Instant::now();
            position = log.append(batch(position, id, 0)).await.unwrap();
            times.push(append.elapsed());
        }
        times
    };
    let alone = append_for("alone", Duration::from_secs(10)).await;
    let ids: Vec<_> = (0..64).map(|caller| format!("caller-{caller}")).collect();
    let callers = ids.iter().map(|id| append_for(id, Duration::from_secs(10)));
    let together = join_all(callers).await.concat();
    let mut opened = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        trial.open("latency").await;
        opened.push(start.elapsed());
    }
    format!(
        "append alone: {}; 64 callers: {}, {} events/s; open: {}",
        percentiles(alone),
        percentiles(together.clone()),
        together.len() / 10,
        percentiles(opened)
    )
}
