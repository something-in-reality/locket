//! The providers on the test locket, each test named as the rule it states.
//!
//! One host, `operator`, runs the providers a test names and the test's own component, which
//! imports `locket:machine`, `locket:dns` and `locket:bucket` as the command does, and sends each
//! plan and apply. Each vendor is a stand-in: [`Cloudflare`] and [`Google`] answer their APIs
//! from an account in memory, and the Mac's directory of guests is a directory of the host. Each
//! component is declared with the memory and grants its `component.toml` states, and the
//! directories its settings name; the components are built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::{Cursor, Read as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use expect_test::expect;
use futures::future::BoxFuture;
use http::{Method, StatusCode};
use kernel::test::Locket;
use kernel::{Message, Native};
use locket::declaration::{Declaration, Platform, Setting, World};
use locket::interface::{BUCKET, DNS, MACHINE};
use locket::provider::{Change, Kind, Machine, Outcome, Ports, Record};
use locket::{Error, Principal};
use manifest::Requirements;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The host the providers run on.
const OPERATOR: &str = "operator";

/// The test's own component, which sends the providers their requests.
const TEST: &str = "test";

/// The provider of DNS records.
const CLOUDFLARE: &str = "cloudflare";

/// The provider of machines and buckets in a Google Cloud project.
const GOOGLE_CLOUD: &str = "google-cloud";

/// The provider of a Mac's guests.
const HYPERVISOR: &str = "hypervisor";

/// The locket's mark on what its providers make.
const MARK: &str = "locket test";

/// The zone the Cloudflare account holds.
const ZONE: &str = "example.org";

/// The Google Cloud project.
const PROJECT: &str = "acme";

/// The directory of images the providers that make machines read.
const IMAGES: &str = "/images";

/// The Mac's directory of guests.
const GUESTS: &str = "/guests";

/// The image every machine is made from.
const IMAGE: &str = "aarch64-linux.raw.zst";

/// The size of the image's disk.
const DISK: usize = 4 << 20;

/// The address Compute Engine assigns an instance.
const ADDRESS: &str = "203.0.113.7";

/// The private key of the test's service account, made for the test alone.
const SERVICE_ACCOUNT_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDZWtayhqClF476
aAQcWPIO39lTG3xov4fwStgAeRUdHVP/YmIaT/TQakxV/N6DU54IUaChSucUnTsk
KYrH57NmXjCgGOcQ9f3jnNu53V/cKzphQINaf4rYTH828235AgKBbgLYSVEQbgs4
GWz5dsibNxzT9fV2kMQfhnLAtY3s1Y84cCuEWs39mkZPe4bcrIawudvL/KMH9Dpd
5Q+Uy/YL5Ln+9oIOeNiC0yLccXn/a6Z+rv5OXvZmHcJqVH+bLqwaE4nYOl1Pe93d
vD64/6cWmjlBDKzSgPW2i2k974ya9EJDNcfyCDeQrX2dl9s93okGEHnUw4FlQ5vf
3d13UPI/AgMBAAECggEAYcp6+kuUD3MwAv21i8OA9KxGLRwat04lLTmfQWc41qaR
Wj+7f7cloHeS7MUen9uJKJkBOlBm82FicHy4UgSvNImAOye5Hmpu1m+GdHNjY72X
QJY0Aw2LPJH+Uoznl7cNxYnngcRK0qeQKKdX3k1RKHR9ZegtjjDH7J8jFg0ZU8pV
f0sbA9Wli0Fjj/dQv0+WfYjUd8lGQijPNqgdeN6235IwFyFA3dPJAJgJa8ohf51Q
vpNh3glyAhjh/Wv9xPfBLqA7XLCKtZ0W+6/H00RZW22x973oOnxYPzXAZg8dC+Yf
HFKDZQ+K1qBngGcbg/2N5F3XPHeFMzorq/QFBrfwYQKBgQD1TMPHXzojpx4t/2jJ
35wUYH9sH1MxqTaMFepJF/dfhof8hsvmoK8YLIFgOFU7YOWQOQ7N5ABilko+x/xH
M1rhZF8UcdfJKaZY2gEtb0/t3UwJjABaRYq2TQFevxf9I97eNoqRfeWZ/5u32dxh
kd35YAqARdra6flsRzqBU/8mdwKBgQDi1gPaEwdEWad/kNV9FTt1leHB43K16VCs
iDK4ugUoZRclv0dGgjhWJuf6RwHtPE4RKvh7apnknH1wcbC7iA8xgJxAx0ucck7A
RZGs8tRN7rwJkCILmOLYdsVO7ehTGThWDNQOQmD0KQwX4949M0b03W9KwBy+6BB+
jNDYdYNceQKBgBloLg8Eaf0vXgzdm3jtVDk4FXqZdAB8yk2QJ4gSl2ipgoRBYfUt
R3V1hqD0tL9FtgFOJ55jszaC4oXGKPcm9o7J2p8/e142lig1zFFsahb1CN8kRRUU
ht2C9FVf7ZgmkvrpI0kWhSWCOBq+0fi5JwihTfUjRxvNiCwS5JhontDZAoGBAJhv
K617xhFnkkkGgoEJKKjvLQQHngmjHcSjzjoXP+oSbQi/zt0SG1vBz3iACUpskSW2
U79UNtDLXPyYWiTb3SHuBJL/ms8qfcN1vNyVXph0i0Z95nMWrbK7tgJBnDNjqlkh
S8u9TbwmbWsMhUdpUxCwUd7Q1UBxYMw6QwqDheA5AoGBAOfMbnrmWOEku6t6qher
RZQDwC4FjCqEbrwA0/KqevAwxTRcIjWbMPvjK+H7S8FsD+i66V/9oelEyiIiXBsv
azpueuQeP1OuG2kUfkNrjnypq+e8XkIlTnFTUB1fbj7SqtRIlbP1KxiDo8kTgmGv
0GOR2Mq++5DnA1+/pGXMsEAf
-----END PRIVATE KEY-----
";

/// Returns an answer of `status` whose body is `body`.
fn answer(status: StatusCode, body: &Value) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::from(body.to_string()));
    *response.status_mut() = status;
    response
}

/// Returns an answer of `status` with no body.
fn empty(status: StatusCode) -> http::Response<Bytes> {
    let mut response = http::Response::new(Bytes::new());
    *response.status_mut() = status;
    response
}

/// Returns `request`'s body as JSON, or null.
fn body(request: &http::Request<Bytes>) -> Value {
    serde_json::from_slice(request.body()).unwrap_or_default()
}

/// A Cloudflare account: its zone's records, an answer it gives every request in place of its
/// own where one is set, and each request it was sent.
#[derive(Debug, Default)]
struct Cloudflare {
    records: Vec<Value>,
    next: u64,
    answer: Option<(StatusCode, Value)>,
    requests: Vec<(Method, String)>,
}

impl Cloudflare {
    /// Adds a record of the account's zone, its comment `comment`.
    fn hold(&mut self, kind: &str, name: &str, content: &str, comment: Option<&str>) {
        self.next += 1;
        let id = format!("r{}", self.next);
        let record = json!({ "id": id, "type": kind, "name": name, "content": content, "ttl": 1, "comment": comment });
        self.records.push(record);
    }

    /// Answers `request` as Cloudflare's API does.
    fn answer(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request
            .uri()
            .path()
            .trim_start_matches("/client/v4/")
            .to_owned();
        self.requests.push((request.method().clone(), path.clone()));
        if let Some((status, body)) = &self.answer {
            return answer(*status, body);
        }
        let ok = |result: Value| {
            answer(
                StatusCode::OK,
                &json!({ "success": true, "errors": [], "result": result }),
            )
        };
        let list = |result: Vec<Value>| {
            let body = json!({ "success": true, "errors": [], "result": result, "result_info": { "total_pages": 1 } });
            answer(StatusCode::OK, &body)
        };
        let segments: Vec<&str> = path.split('/').collect();
        match (request.method().clone(), segments.as_slice()) {
            (Method::GET, ["zones"]) => list(vec![json!({ "id": "z1", "name": ZONE })]),
            (Method::GET, ["zones", "z1", "dns_records"]) => list(self.records.clone()),
            (Method::POST, ["zones", "z1", "dns_records"]) => {
                let written = body(request);
                self.next += 1;
                let mut record = written.clone();
                record["id"] = json!(format!("r{}", self.next));
                self.records.push(record.clone());
                ok(record)
            }
            (Method::PATCH, ["zones", "z1", "dns_records", id]) => {
                let written = body(request);
                match self.records.iter_mut().find(|record| record["id"] == *id) {
                    Some(record) => {
                        let id = record["id"].clone();
                        *record = written;
                        record["id"] = id;
                        ok(record.clone())
                    }
                    None => answer(
                        StatusCode::NOT_FOUND,
                        &json!({ "errors": [{ "code": 81044, "message": "Record does not exist." }] }),
                    ),
                }
            }
            (Method::DELETE, ["zones", "z1", "dns_records", id]) => {
                self.records.retain(|record| record["id"] != *id);
                ok(json!({ "id": id }))
            }
            _ => answer(
                StatusCode::NOT_FOUND,
                &json!({ "errors": [{ "code": 7003, "message": "No route for that URI" }] }),
            ),
        }
    }

    /// Returns each request that is no read.
    fn writes(&self) -> Vec<(Method, String)> {
        self.requests
            .iter()
            .filter(|(method, _)| method != Method::GET)
            .cloned()
            .collect()
    }
}

/// A Google Cloud project: its instances, firewall rules, images and buckets by name, its
/// objects by bucket and name, the uploads in progress, and each upload completed.
#[derive(Debug, Default)]
struct Google {
    instances: BTreeMap<String, Value>,
    firewalls: BTreeMap<String, Value>,
    images: BTreeMap<String, Value>,
    buckets: BTreeMap<String, Value>,
    objects: BTreeMap<(String, String), Vec<u8>>,
    uploads: BTreeMap<String, (String, String, Vec<u8>)>,
    uploaded: Vec<(String, Vec<u8>)>,
}

/// Returns Compute Engine's answer that an operation is done.
fn done() -> http::Response<Bytes> {
    let link = format!(
        "https://compute.googleapis.com/compute/v1/projects/{PROJECT}/global/operations/operation-1"
    );
    answer(
        StatusCode::OK,
        &json!({ "kind": "compute#operation", "status": "DONE", "selfLink": link }),
    )
}

/// Returns Google's answer that `what` is absent.
fn absent(what: &str) -> http::Response<Bytes> {
    answer(
        StatusCode::NOT_FOUND,
        &json!({ "error": { "code": 404, "message": format!("{what} was not found") } }),
    )
}

impl Google {
    /// Answers `request` as Google's APIs do.
    fn answer(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let (host, path) = (
            request.uri().host().unwrap_or_default(),
            request.uri().path(),
        );
        let method = request.method().clone();
        let compute = format!("/compute/v1/projects/{PROJECT}/");
        match host {
            "oauth2.googleapis.com" => answer(
                StatusCode::OK,
                &json!({ "access_token": "ya29.test", "expires_in": 3600, "token_type": "Bearer" }),
            ),
            "compute.googleapis.com" => {
                let path = path
                    .strip_prefix(compute.as_str())
                    .unwrap_or(path)
                    .to_owned();
                self.compute(&method, &path, body(request))
            }
            _ => self.storage(request),
        }
    }

    /// Answers a request of Compute Engine's API of `path`, under the project.
    fn compute(&mut self, method: &Method, path: &str, body: Value) -> http::Response<Bytes> {
        let segments: Vec<&str> = path.split('/').collect();
        let items = |values: &BTreeMap<String, Value>| json!({ "items": values.values().collect::<Vec<_>>() });
        match (method.clone(), segments.as_slice()) {
            (Method::GET, ["aggregated", "instances"]) => {
                let mut zones: BTreeMap<String, Vec<Value>> = BTreeMap::new();
                for instance in self.instances.values() {
                    let zone = instance["zone"]
                        .as_str()
                        .unwrap_or_default()
                        .rsplit('/')
                        .next()
                        .unwrap_or_default();
                    zones
                        .entry(format!("zones/{zone}"))
                        .or_default()
                        .push(instance.clone());
                }
                let items: BTreeMap<String, Value> = zones
                    .into_iter()
                    .map(|(zone, instances)| (zone, json!({ "instances": instances })))
                    .collect();
                answer(StatusCode::OK, &json!({ "items": items }))
            }
            (Method::POST, ["zones", zone, "instances"]) => {
                let mut instance = body;
                let name = instance["name"].as_str().unwrap_or_default().to_owned();
                let link = format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}");
                instance["zone"] = json!(format!("{link}/zones/{zone}"));
                instance["machineType"] = json!(format!(
                    "{link}/{}",
                    instance["machineType"].as_str().unwrap_or_default()
                ));
                if let Some(disks) = instance["disks"].as_array_mut() {
                    for disk in disks {
                        let size = disk["initializeParams"]["diskSizeGb"]
                            .as_str()
                            .unwrap_or("10")
                            .to_owned();
                        disk["diskSizeGb"] = json!(size);
                    }
                }
                instance["networkInterfaces"][0]["networkIP"] = json!("10.128.0.2");
                instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"] = json!(ADDRESS);
                self.instances.insert(name, instance);
                done()
            }
            (Method::GET, ["zones", _, "instances", name]) => match self.instances.get(*name) {
                Some(instance) => answer(StatusCode::OK, instance),
                None => absent(name),
            },
            (Method::DELETE, ["zones", _, "instances", name]) => match self.instances.remove(*name)
            {
                Some(_) => done(),
                None => absent(name),
            },
            (Method::GET, ["global", "images"]) => answer(StatusCode::OK, &items(&self.images)),
            (Method::POST, ["global", "images"]) => {
                let mut image = body;
                image["status"] = json!("READY");
                let name = image["name"].as_str().unwrap_or_default().to_owned();
                self.images.insert(name, image);
                done()
            }
            (Method::DELETE, ["global", "images", name]) => match self.images.remove(*name) {
                Some(_) => done(),
                None => absent(name),
            },
            (Method::GET, ["global", "firewalls"]) => {
                answer(StatusCode::OK, &items(&self.firewalls))
            }
            (Method::GET, ["global", "firewalls", name]) => match self.firewalls.get(*name) {
                Some(rule) => answer(StatusCode::OK, rule),
                None => absent(name),
            },
            (Method::POST, ["global", "firewalls"]) => {
                let name = body["name"].as_str().unwrap_or_default().to_owned();
                self.firewalls.insert(name, body);
                done()
            }
            (Method::PATCH, ["global", "firewalls", name]) => {
                self.firewalls.insert((*name).to_owned(), body);
                done()
            }
            (Method::DELETE, ["global", "firewalls", name]) => match self.firewalls.remove(*name) {
                Some(_) => done(),
                None => absent(name),
            },
            _ => absent(path),
        }
    }

    /// Answers a request of Cloud Storage's APIs.
    fn storage(&mut self, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().to_owned();
        let query: BTreeMap<String, String> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match (request.method().clone(), segments.as_slice()) {
            (Method::GET, ["storage", "v1", "b"]) => {
                let items: Vec<&Value> = self.buckets.values().collect();
                answer(
                    StatusCode::OK,
                    &json!({ "kind": "storage#buckets", "items": items }),
                )
            }
            (Method::POST, ["storage", "v1", "b"]) => {
                let mut bucket = body(request);
                let name = bucket["name"].as_str().unwrap_or_default().to_owned();
                if bucket["storageClass"].is_null() {
                    bucket["storageClass"] = json!("STANDARD");
                }
                let location = bucket["location"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                bucket["location"] = json!(location);
                self.buckets.insert(name, bucket.clone());
                answer(StatusCode::OK, &bucket)
            }
            (Method::GET, ["storage", "v1", "b", name]) => match self.buckets.get(*name) {
                Some(bucket) => answer(StatusCode::OK, bucket),
                None => absent(name),
            },
            (Method::DELETE, ["storage", "v1", "b", name]) => match self.buckets.remove(*name) {
                Some(_) => empty(StatusCode::NO_CONTENT),
                None => absent(name),
            },
            (Method::DELETE, ["storage", "v1", "b", bucket, "o", object]) => {
                match self
                    .objects
                    .remove(&((*bucket).to_owned(), (*object).to_owned()))
                {
                    Some(_) => empty(StatusCode::NO_CONTENT),
                    None => absent(object),
                }
            }
            (Method::POST, ["upload", "storage", "v1", "b", bucket, "o"]) => {
                let id = (self.uploads.len() + self.uploaded.len()).to_string();
                let object = query.get("name").cloned().unwrap_or_default();
                self.uploads
                    .insert(id.clone(), ((*bucket).to_owned(), object, Vec::new()));
                let session = format!(
                    "https://storage.googleapis.com/upload/storage/v1/b/{bucket}/o?uploadType=resumable&upload_id={id}"
                );
                let mut response = empty(StatusCode::OK);
                let location = session.parse().expect("a session is a header's value");
                response
                    .headers_mut()
                    .insert(http::header::LOCATION, location);
                response
            }
            (Method::PUT, ["upload", "storage", "v1", "b", _, "o"]) => {
                let id = query.get("upload_id").cloned().unwrap_or_default();
                let range = request.headers().get(http::header::CONTENT_RANGE);
                let range = range
                    .and_then(|range| range.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                let Some((bucket, object, mut bytes)) = self.uploads.remove(&id) else {
                    return absent(&id);
                };
                bytes.extend_from_slice(request.body());
                if range.ends_with("/*") {
                    let held = format!("bytes=0-{}", bytes.len() - 1);
                    self.uploads.insert(id, (bucket, object, bytes));
                    let mut response = empty(StatusCode::PERMANENT_REDIRECT);
                    response.headers_mut().insert(
                        http::header::RANGE,
                        held.parse().expect("a range is a header's value"),
                    );
                    return response;
                }
                self.uploaded.push((object.clone(), bytes.clone()));
                self.objects.insert((bucket, object.clone()), bytes);
                answer(StatusCode::OK, &json!({ "name": object }))
            }
            _ => absent(&path),
        }
    }
}

/// The test's own component: it sends the providers their requests, as the command does.
struct Command;

impl Native for Command {
    fn name(&self) -> &str {
        TEST
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async { Err(Error::Reject("the test exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the directory of the component `name`.
fn source(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../components")
        .join(name)
}

/// Returns the file of the built component `name`.
fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{}.wasm", name.replace('-', "_")))
}

/// Returns what the `component.toml` of the component `name` states.
fn requirements(name: &str) -> Requirements {
    let path = source(name).join(Requirements::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    Requirements::parse(&text).unwrap_or_else(|error| panic!("`{name}`: {error}"))
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns a zstd frame of `disk` in raw blocks, stating its size, as an image is.
fn frame(disk: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xe0];
    frame.extend((disk.len() as u64).to_le_bytes());
    let blocks: Vec<&[u8]> = disk.chunks(1 << 16).collect();
    for (at, block) in blocks.iter().enumerate() {
        let last = u32::from(at + 1 == blocks.len());
        let header = last | ((block.len() as u32) << 3);
        frame.extend(&header.to_le_bytes()[..3]);
        frame.extend(*block);
    }
    frame
}

/// Returns a raw GPT disk of [`DISK`] bytes whose ESP is a FAT volume holding `EFI/BOOT`.
fn disk() -> Vec<u8> {
    let mut disk = Cursor::new(vec![0; DISK]);
    let table = gpt::GptConfig::new().writable(true);
    let mut table = table.create_from_device(&mut disk, None).expect("a table");
    let id = table.add_partition("esp", 2 << 20, gpt::partition_types::EFI, 0, None);
    let esp = table.partitions()[&id.expect("a partition")].clone();
    table.write().expect("the table");
    let sector = gpt::disk::LogicalBlockSize::Lb512;
    let start = esp.bytes_start(sector).expect("its start") as usize;
    let end = start + esp.bytes_len(sector).expect("its length") as usize;
    let mut disk = disk.into_inner();
    let mut volume = Cursor::new(disk[start..end].to_vec());
    fatfs::format_volume(&mut volume, fatfs::FormatVolumeOptions::new()).expect("FAT");
    {
        let fat = fatfs::FileSystem::new(&mut volume, fatfs::FsOptions::new()).expect("FAT");
        fat.root_dir().create_dir("EFI").expect("a directory");
        fat.unmount().expect("unmounted");
    }
    disk[start..end].copy_from_slice(&volume.into_inner());
    disk
}

/// Returns the bytes of the file `locket` at the root of the FAT volume `volume`.
fn credential<V: std::io::Read + std::io::Write + std::io::Seek>(volume: V) -> Vec<u8> {
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("a FAT volume");
    let mut file = fat
        .root_dir()
        .open_file("locket")
        .expect("the credential's file");
    let mut held = Vec::new();
    file.read_to_end(&mut held).expect("its bytes");
    held
}

/// Returns the bytes of the ESP of `disk`, a raw GPT disk.
fn esp(disk: Vec<u8>) -> Vec<u8> {
    let table = gpt::GptConfig::new()
        .writable(false)
        .open_from_device(Cursor::new(disk.clone()));
    let table = table.expect("a partition table");
    let sector = *table.logical_block_size();
    let esp = table
        .partitions()
        .values()
        .find(|partition| partition.part_type_guid == gpt::partition_types::EFI);
    let esp = esp.expect("an ESP");
    let start = esp.bytes_start(sector).expect("its start") as usize;
    disk[start..start + esp.bytes_len(sector).expect("its length") as usize].to_vec()
}

/// A test locket running providers, and their vendors' accounts.
struct Test {
    locket: Locket,
    cloudflare: Arc<Mutex<Cloudflare>>,
    google: Arc<Mutex<Google>>,
}

/// Returns the running test locket with the providers `names` on [`OPERATOR`], and the image
/// written in [`IMAGES`].
async fn built(names: &[&str]) -> Test {
    let cloudflare = Arc::new(Mutex::new(Cloudflare::default()));
    let google = Arc::new(Mutex::new(Google::default()));
    let world = World {
        imports: vec![MACHINE.into(), DNS.into(), BUCKET.into()],
        exports: Vec::new(),
    };
    let mut builder =
        Locket::builder()
            .seed(16)
            .host(OPERATOR)
            .native(&[OPERATOR], world, |_: &str| Command);
    for host in requirements(CLOUDFLARE).grants.http {
        let account = cloudflare.clone();
        builder = builder.vendor(&host, move |request| {
            let answer = account
                .lock()
                .expect("the account is whole")
                .answer(&request);
            async move { answer }
        });
    }
    for host in requirements(GOOGLE_CLOUD).grants.http {
        let project = google.clone();
        builder = builder.vendor(&host, move |request| {
            let answer = project
                .lock()
                .expect("the project is whole")
                .answer(&request);
            async move { answer }
        });
    }
    let key = json!({
        "type": "service_account",
        "client_email": format!("locket@{PROJECT}.iam.gserviceaccount.com"),
        "private_key": SERVICE_ACCOUNT_KEY,
        "token_uri": "https://oauth2.googleapis.com/token",
    });
    for &name in names {
        let settings: BTreeMap<String, String> = match name {
            CLOUDFLARE => vec![("token", "cloudflare-token".to_owned())],
            GOOGLE_CLOUD => vec![
                ("project", PROJECT.to_owned()),
                ("service-account", key.to_string()),
                (provider::image::IMAGES, IMAGES.to_owned()),
            ],
            _ => vec![
                ("guests", GUESTS.to_owned()),
                (provider::image::IMAGES, IMAGES.to_owned()),
            ],
        }
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
        let requirements = requirements(name);
        let grants = requirements
            .grants(name, &settings)
            .unwrap_or_else(|error| panic!("`{name}`: {error}"));
        builder = builder
            .component(name, wasm(name), &[OPERATOR])
            .edit(name, move |component| {
                component.memory = requirements.memory;
                component.grants = grants;
                component.settings = settings
                    .into_iter()
                    .map(|(name, value)| (name, Setting::Value(value)))
                    .collect();
            });
    }
    let locket = builder.build().await;
    within(120, locket.running()).await;
    let images = locket
        .directories(OPERATOR)
        .root
        .join(IMAGES.trim_start_matches('/'));
    std::fs::create_dir_all(&images).expect("the directory of images");
    std::fs::write(images.join(IMAGE), frame(&disk())).expect("the image");
    Test {
        locket,
        cloudflare,
        google,
    }
}

impl Test {
    /// Sends `function` of `interface` of `component` its parameters `params`, and returns its
    /// answer.
    async fn ask<P: Serialize, R: DeserializeOwned>(
        &self,
        component: &str,
        interface: &str,
        function: &str,
        params: &P,
    ) -> Result<R, Error> {
        let target = self
            .locket
            .host(OPERATOR)
            .export(TEST, component, interface, None);
        let target = target.expect("the declaration states the provider");
        let response = within(600, target.call(function, Message::of(params))).await;
        let response =
            response.unwrap_or_else(|error| panic!("`{component}` does not answer: {error}"));
        locket::decode::<Result<R, Error>>(&response.bytes).expect("the answer decodes")
    }

    /// Returns `component`'s plan of `stated`, of `interface`.
    async fn plan<R: Serialize + DeserializeOwned>(
        &self,
        component: &str,
        interface: &str,
        stated: &[R],
    ) -> Result<Vec<Change<R>>, Error> {
        self.ask(component, interface, "plan", &(stated,)).await
    }

    /// Returns the outcomes of `component`'s apply of `changes`, of `interface`.
    async fn apply<R: Serialize + DeserializeOwned>(
        &self,
        component: &str,
        interface: &str,
        changes: &[Change<R>],
    ) -> Result<Vec<Outcome<R>>, Error> {
        self.ask(component, interface, "apply", &(changes,)).await
    }

    /// Returns the Cloudflare account.
    fn cloudflare(&self) -> std::sync::MutexGuard<'_, Cloudflare> {
        self.cloudflare.lock().expect("the account is whole")
    }

    /// Returns the Google Cloud project.
    fn google(&self) -> std::sync::MutexGuard<'_, Google> {
        self.google.lock().expect("the project is whole")
    }
}

/// Returns a record of the zone.
fn record(name: &str, kind: Kind, value: &str) -> Record {
    Record {
        name: name.into(),
        kind,
        value: value.into(),
    }
}

/// Returns the records the tests state.
fn records() -> Vec<Record> {
    vec![
        record("www.example.org", Kind::A, "192.0.2.1"),
        record("example.org", Kind::Mx, "10 mail.example.org"),
        record("_dmarc.example.org", Kind::Txt, "v=DMARC1; p=reject"),
    ]
}

/// Returns the machine of the host `host`, its credential `credential`.
fn machine(host: &str, settings: &[(&str, &str)], credential: &[u8]) -> Machine {
    Machine {
        host: host.into(),
        platform: Platform::Aarch64Linux,
        settings: settings
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        image: IMAGE.into(),
        credential: credential.to_vec(),
        addresses: Vec::new(),
        ports: Ports {
            tcp: vec![22, 443],
            udp: Vec::new(),
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_of_an_empty_account_lists_everything_declared_as_to_make_and_changes_nothing() {
    let test = built(&[CLOUDFLARE]).await;
    let plan = test
        .plan(CLOUDFLARE, DNS, &records())
        .await
        .expect("a plan");
    assert_eq!(
        plan,
        records()
            .into_iter()
            .map(Change::Create)
            .collect::<Vec<_>>()
    );
    let lines: Vec<String> = plan.iter().map(ToString::to_string).collect();
    expect![[r#"
        + www.example.org A 192.0.2.1
        + example.org MX 10 mail.example.org
        + _dmarc.example.org TXT v=DMARC1; p=reject"#]]
    .assert_eq(&lines.join("\n"));
    assert_eq!(test.cloudflare().writes(), []);
    assert!(test.cloudflare().records.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_makes_exactly_the_plan_s_changes_marked_and_a_second_plan_is_empty() {
    let test = built(&[CLOUDFLARE]).await;
    let plan = test
        .plan(CLOUDFLARE, DNS, &records())
        .await
        .expect("a plan");
    let outcomes = test.apply(CLOUDFLARE, DNS, &plan).await.expect("an apply");
    assert_eq!(
        outcomes,
        records().into_iter().map(Outcome::Made).collect::<Vec<_>>()
    );
    let writes = test.cloudflare().writes();
    assert_eq!(
        writes,
        vec![(Method::POST, "zones/z1/dns_records".to_owned()); 3]
    );
    let held = test.cloudflare().records.clone();
    assert_eq!(held.len(), 3);
    assert!(
        held.iter().all(|record| record["comment"] == MARK),
        "{held:?}"
    );
    assert_eq!(test.plan(CLOUDFLARE, DNS, &records()).await, Ok(Vec::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thing_the_provider_did_not_mark_is_never_changed_or_deleted_and_a_declared_name_it_holds_is_refused()
 {
    let test = built(&[CLOUDFLARE]).await;
    test.cloudflare()
        .hold("A", "www.example.org", "198.51.100.7", None);
    test.cloudflare().hold(
        "A",
        "other.example.org",
        "198.51.100.8",
        Some("locket elsewhere"),
    );
    let held = test.cloudflare().records.clone();
    let refused = test.plan(CLOUDFLARE, DNS, &records()).await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
    let mail = [record("mail.example.org", Kind::A, "192.0.2.2")];
    let plan = test.plan(CLOUDFLARE, DNS, &mail).await;
    assert_eq!(plan, Ok(vec![Change::Create(mail[0].clone())]));
    let other = record("other.example.org", Kind::A, "198.51.100.8");
    let forged = [
        Change::Update {
            from: other.clone(),
            to: record("other.example.org", Kind::A, "192.0.2.9"),
        },
        Change::Delete(other),
        Change::Delete(record("www.example.org", Kind::A, "198.51.100.7")),
    ];
    let outcomes = test
        .apply(CLOUDFLARE, DNS, &forged)
        .await
        .expect("an apply");
    assert!(matches!(outcomes[0], Outcome::Failed(_)), "{outcomes:?}");
    assert_eq!(test.cloudflare().writes(), []);
    assert_eq!(test.cloudflare().records, held);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thing_marked_and_no_longer_declared_is_planned_as_a_deletion() {
    let test = built(&[CLOUDFLARE]).await;
    let plan = test
        .plan(CLOUDFLARE, DNS, &records())
        .await
        .expect("a plan");
    test.apply(CLOUDFLARE, DNS, &plan).await.expect("an apply");
    let kept = &records()[..1];
    let plan = test.plan(CLOUDFLARE, DNS, kept).await.expect("a plan");
    let deleted: Vec<Change<Record>> = records()[1..].iter().cloned().map(Change::Delete).collect();
    assert_eq!(plan, deleted);
    assert_eq!(
        test.apply(CLOUDFLARE, DNS, &plan).await,
        Ok(vec![Outcome::Deleted, Outcome::Deleted])
    );
    assert_eq!(test.cloudflare().records.len(), 1);
    assert_eq!(test.plan(CLOUDFLARE, DNS, kept).await, Ok(Vec::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_vendor_s_rate_limit_is_retry_and_a_refused_request_is_reject_with_the_vendor_s_reason() {
    let test = built(&[CLOUDFLARE]).await;
    let limited = json!({ "success": false, "errors": [{ "code": 971, "message": "Please wait and consider throttling your request speed" }] });
    test.cloudflare().answer = Some((StatusCode::TOO_MANY_REQUESTS, limited));
    let retried = test.plan(CLOUDFLARE, DNS, &records()).await;
    assert!(matches!(retried, Err(Error::Retry(_))), "{retried:?}");
    let refused = json!({ "success": false, "errors": [{ "code": 9109, "message": "Invalid access token" }] });
    test.cloudflare().answer = Some((StatusCode::FORBIDDEN, refused));
    let rejected = test.plan(CLOUDFLARE, DNS, &records()).await;
    assert!(
        matches!(&rejected, Err(Error::Reject(reason)) if reason.contains("9109: Invalid access token")),
        "{rejected:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn google_cloud_makes_a_machine_with_its_host_s_credential_on_a_volume_of_its_own() {
    let test = built(&[GOOGLE_CLOUD]).await;
    let settings = [
        ("zone", "us-central1-a"),
        ("machine-type", "c4a-standard-1"),
    ];
    let forge = machine("forge", &settings, b"the credential of forge");
    let plan = test
        .plan(GOOGLE_CLOUD, MACHINE, std::slice::from_ref(&forge))
        .await;
    assert_eq!(plan, Ok(vec![Change::Create(forge.clone())]));
    let outcomes = test
        .apply(GOOGLE_CLOUD, MACHINE, &[Change::Create(forge.clone())])
        .await;
    let Ok([Outcome::Made(made)]) = outcomes.as_deref() else {
        panic!("one machine is made: {outcomes:?}");
    };
    assert_eq!(
        (made.host.as_str(), made.credential.as_slice()),
        ("forge", &b""[..])
    );
    assert_eq!(made.addresses.first().map(String::as_str), Some(ADDRESS));
    let (volume, instance) = {
        let google = test.google();
        let volume = google
            .uploaded
            .iter()
            .find(|(object, _)| object == "volume.tar.gz");
        let volume = volume
            .expect("the credential's volume is uploaded")
            .1
            .clone();
        (volume, google.instances["test-forge"].clone())
    };
    assert_eq!(instance["labels"]["locket"], "test");
    assert_eq!(
        instance["disks"][1]["initializeParams"]["sourceImage"],
        format!("projects/{PROJECT}/global/images/test-forge-volume")
    );
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(volume.as_slice()));
    let mut entries = archive.entries().expect("the archive's entries");
    let mut entry = entries.next().expect("one entry").expect("an entry");
    let mut fat = vec![0; provider::disk::VOLUME as usize];
    entry.read_exact(&mut fat).expect("the volume");
    assert_eq!(credential(Cursor::new(fat)), b"the credential of forge");
    assert!(
        test.google().buckets.is_empty(),
        "the staging bucket is deleted"
    );
    assert_eq!(
        test.plan(GOOGLE_CLOUD, MACHINE, std::slice::from_ref(&forge))
            .await,
        Ok(Vec::new())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn hypervisor_makes_a_guest_with_its_host_s_credential_on_its_esp_and_deletes_it_once_undeclared()
 {
    let test = built(&[HYPERVISOR]).await;
    let dev = machine("dev", &[], b"the credential of dev");
    let plan = test
        .plan(HYPERVISOR, MACHINE, std::slice::from_ref(&dev))
        .await;
    assert_eq!(plan, Ok(vec![Change::Create(dev.clone())]));
    let outcomes = test
        .apply(HYPERVISOR, MACHINE, &[Change::Create(dev.clone())])
        .await;
    let made = Machine {
        credential: Vec::new(),
        ..dev.clone()
    };
    assert_eq!(outcomes, Ok(vec![Outcome::Made(made.clone())]));
    let guest = test
        .locket
        .directories(OPERATOR)
        .root
        .join(GUESTS.trim_start_matches('/'))
        .join("dev");
    let written = std::fs::read(guest.join("disk.raw")).expect("the guest's disk");
    assert_eq!(written.len(), DISK);
    assert_eq!(
        credential(Cursor::new(esp(written))),
        b"the credential of dev"
    );
    let marked = std::fs::read_to_string(guest.join("locket.json")).expect("the guest's mark");
    assert!(
        marked.contains(MARK) && !marked.contains("credential"),
        "{marked}"
    );
    assert_eq!(
        test.plan(HYPERVISOR, MACHINE, std::slice::from_ref(&dev))
            .await,
        Ok(Vec::new())
    );
    let plan = test.plan::<Machine>(HYPERVISOR, MACHINE, &[]).await;
    assert_eq!(plan, Ok(vec![Change::Delete(made.clone())]));
    let outcomes = test
        .apply(HYPERVISOR, MACHINE, &[Change::Delete(made)])
        .await;
    assert_eq!(outcomes, Ok(vec![Outcome::Deleted]));
    assert!(!guest.exists(), "the guest's directory is deleted");
}

/// Returns whether `interface` is of `wasi:cli`, `wasi:clocks` or `wasi:random`, at any version:
/// the kernel serves them to every component with no grant, and Rust's std imports them.
fn served(interface: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| interface.starts_with(package))
}

/// Returns the interfaces `world.wit` of the component `name` imports and exports, but those
/// [`served`] names.
fn stated(name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(source(name)).expect("the world resolves");
    let world = resolve
        .select_world(&[package], None)
        .expect("the package states one world");
    let world = &resolve.worlds[world];
    let interface = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    let unserved = |interface: &String| !served(interface);
    let imports = world
        .imports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    let exports = world
        .exports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    (imports, exports)
}

#[tokio::test(flavor = "multi_thread")]
async fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    let names = [CLOUDFLARE, GOOGLE_CLOUD, HYPERVISOR];
    let mut builder = Locket::builder().host(OPERATOR);
    for name in names {
        builder = builder.component(name, wasm(name), &[]);
    }
    let locket = builder.build().await;
    let unserved = |interfaces: &[String]| -> BTreeSet<String> {
        interfaces
            .iter()
            .filter(|interface| !served(interface))
            .cloned()
            .collect()
    };
    for name in names {
        let built = &locket.declaration().components[name].world;
        let built = (unserved(&built.imports), unserved(&built.exports));
        assert_eq!(
            built,
            stated(name),
            "`{name}`: the built component, then its world.wit"
        );
    }
}
