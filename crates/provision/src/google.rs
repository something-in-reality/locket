//! `google`: Compute Engine's instances, static addresses and firewall rules, and the image an
//! instance boots, staged through a Cloud Storage bucket.
//!
//! An account is `providers/google/<account>.toml`, which names the project, and its token is a
//! service account's key as JSON, which `gcp_auth` exchanges for an hour's access token. Every
//! call is Compute Engine's or Cloud Storage's REST API over [`reqwest`]; a call that starts an
//! operation waits for it with `operations.wait`, and carries a request id derived from its
//! record's offset, so the same call sent again is the same operation.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::OpenOptions;
use std::io::{self, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use gcp_auth::TokenProvider;
use identity::Name;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Method, RequestBuilder};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::time::Instant;

use crate::Mark;
use crate::http::{self, Call, Failure};
use crate::plan::{Fields, Listed, Value};
use crate::record::Kind as ResourceKind;

/// The scope of every token: the projects' resources.
const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

/// Compute Engine's API.
const COMPUTE: &str = "https://compute.googleapis.com/compute/v1/";

/// Cloud Storage's API.
const STORAGE: &str = "https://storage.googleapis.com/";

/// The longest Compute Engine name.
pub(crate) const NAME_LENGTH: usize = 63;

/// The field an address holds the IPv4 address it reserves in.
pub(crate) const ADDRESS: &str = "address";

/// The field of a firewall rule's policy.
const INGRESS: &str = "ingress";

/// The policy of every firewall rule belmont creates.
const INGRESS_ALL: &str = "all; the host's firewall decides";

/// How long one operation has to finish: an image from a few GiB takes minutes.
const OPERATION: Duration = Duration::from_mins(15);

/// How long one `operations.wait` has to answer: it answers within two minutes.
const WAIT: Duration = Duration::from_secs(150);

/// How long an upload of a packed image has to finish.
const UPLOAD: Duration = Duration::from_mins(30);

/// The object a packed image is uploaded as.
const OBJECT: &str = "disk.tar.gz";

/// A gibibyte: Compute Engine imports a raw disk whose size is a multiple of it.
const GIB: u64 = 1 << 30;

/// A Compute Engine resource, with the name the project tells it from its siblings by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Kind {
    /// A static external address of a region.
    Address {
        /// The region.
        region: String,
        /// The address's name.
        name: String,
    },
    /// A virtual machine. Its zone is a declared field.
    Instance {
        /// The instance's name.
        name: String,
    },
    /// A firewall rule of the `default` network.
    Firewall {
        /// The rule's name.
        name: String,
    },
}

impl Kind {
    /// Returns the kind's name: `address`, `instance` or `firewall`.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Kind::Address { .. } => "address",
            Kind::Instance { .. } => "instance",
            Kind::Firewall { .. } => "firewall",
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `address/<region>/<name>`, `instance/<name>` or `firewall/<name>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Address { region, name } => write!(f, "address/{region}/{name}"),
            Kind::Instance { name } => write!(f, "instance/{name}"),
            Kind::Firewall { name } => write!(f, "firewall/{name}"),
        }
    }
}

/// A host's `instance.google` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Instance {
    /// The machine type, gcloud's `--machine-type`.
    pub(crate) machine_type: String,
    /// The zone, as `us-west1-b`.
    pub(crate) zone: String,
    /// The boot disk's size in GB, gcloud's `--boot-disk-size`.
    pub(crate) boot_disk_size: u32,
    /// The host's public name: with it the host has a static address, a firewall rule passing
    /// all ingress, and an `A` record.
    pub(crate) hostname: Option<String>,
}

/// `providers/google/<account>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    /// The project's id.
    pub(crate) project: String,
}

/// Returns the name of `host`'s instance, address and firewall rule in `cluster`:
/// `belmont-<cluster>-<host>`, which begins with a letter as Compute Engine requires.
pub(crate) fn name(cluster: &Name, host: &Name) -> String {
    format!("belmont-{cluster}-{host}")
}

/// Returns the region of `zone`: the zone less its last `-<letter>`.
pub(crate) fn region(zone: &str) -> Option<&str> {
    let (region, letter) = zone.rsplit_once('-')?;
    let letter = letter.len() == 1 && letter.bytes().all(|byte| byte.is_ascii_lowercase());
    (letter && region.contains('-')).then_some(region)
}

impl Instance {
    /// Returns the declared fields of the instance: its machine, and that it runs.
    pub(crate) fn fields(&self) -> Fields<Value> {
        Fields::from([
            (
                String::from("machine-type"),
                Value::Known(Json::from(self.machine_type.clone())),
            ),
            (
                String::from("zone"),
                Value::Known(Json::from(self.zone.clone())),
            ),
            (
                String::from("boot-disk-size"),
                Value::Known(Json::from(self.boot_disk_size.to_string())),
            ),
            (String::from("status"), Value::Known(Json::from("RUNNING"))),
        ])
    }
}

/// Returns the declared fields of a firewall rule.
pub(crate) fn firewall_fields() -> Fields<Value> {
    Fields::from([(String::from(INGRESS), Value::Known(Json::from(INGRESS_ALL)))])
}

/// Returns whether a change of `field` of a resource of `kind` needs a new resource: an
/// instance's zone and boot disk.
pub(crate) fn replaces(kind: &Kind, field: &str) -> bool {
    matches!(kind, Kind::Instance { .. }) && matches!(field, "zone" | "boot-disk-size")
}

/// Returns the last segment of a resource's URL, which Compute Engine gives a zone, a region
/// and a machine type as.
fn last(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

/// Returns a request id derived from `offset`, the record a change was begun with: a UUID,
/// version 4 in form, from BLAKE3 of the offset and the resource.
pub(crate) fn request_id(offset: log::Offset, resource: &str) -> String {
    let mut hasher = blake3::Hasher::new_derive_key("belmont 2026-11-19 compute request id");
    hasher.update(offset.to_string().as_bytes());
    hasher.update(resource.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = data_encoding::HEXLOWER.encode(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// An image staged for an instance: its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Image(pub(crate) String);

/// A Compute Engine operation, as an insert, a delete or an action returns it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    name: String,
    status: String,
    target_id: Option<String>,
    zone: Option<String>,
    region: Option<String>,
    error: Option<OperationError>,
}

/// An operation's errors.
#[derive(Debug, Deserialize)]
struct OperationError {
    #[serde(default)]
    errors: Vec<ErrorItem>,
}

/// One of an operation's errors.
#[derive(Debug, Deserialize)]
struct ErrorItem {
    code: String,
    message: String,
}

/// A list's page.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    #[serde(default = "Vec::new")]
    items: Vec<T>,
    next_page_token: Option<String>,
}

/// An aggregated list's page: each scope's items under the field its kind names.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Aggregated {
    #[serde(default)]
    items: BTreeMap<String, BTreeMap<String, Json>>,
    next_page_token: Option<String>,
}

/// An instance, as Compute Engine holds it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComputeInstance {
    id: String,
    name: String,
    status: String,
    zone: String,
    machine_type: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    disks: Vec<AttachedDisk>,
}

/// A disk of an instance.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachedDisk {
    #[serde(default)]
    boot: bool,
    disk_size_gb: Option<String>,
}

/// An address, as Compute Engine holds it.
#[derive(Debug, Deserialize)]
struct ComputeAddress {
    id: String,
    name: String,
    region: String,
    address: String,
    description: Option<String>,
}

/// A firewall rule, as Compute Engine holds it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComputeFirewall {
    id: String,
    name: String,
    description: Option<String>,
    #[serde(default)]
    allowed: Vec<Json>,
    #[serde(default)]
    source_ranges: Vec<String>,
}

/// An image or a bucket, as far as its mark.
#[derive(Debug, Deserialize)]
struct Labelled {
    name: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

/// One account's client: the project, the token's provider, and the cluster's mark.
#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    token: Arc<dyn TokenProvider>,
    project: String,
    mark: Mark,
    compute: String,
    storage: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("project", &self.project)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Returns the client of `account`, whose tokens `token` provides, marking what it creates
    /// with `mark`.
    pub(crate) fn new(account: &Account, token: Arc<dyn TokenProvider>, mark: Mark) -> Client {
        Client::at(account, token, mark, COMPUTE, STORAGE)
    }

    /// Returns the client of `account` against the APIs at `compute` and `storage`.
    pub(crate) fn at(
        account: &Account,
        token: Arc<dyn TokenProvider>,
        mark: Mark,
        compute: &str,
        storage: &str,
    ) -> Client {
        Client {
            http: http::client(),
            token,
            project: account.project.clone(),
            mark,
            compute: compute.to_owned(),
            storage: storage.to_owned(),
        }
    }

    /// Returns the URL of `path` within the project in Compute Engine's API.
    fn compute(&self, path: &str) -> String {
        format!("{}projects/{}/{path}", self.compute, self.project)
    }

    /// Sends `method` to `url` with `query`, the request as `build` completes it, and reads
    /// the answer as `T`.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, &str)],
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Call<T> {
        let token = self.token.token(&[SCOPE]).await.map_err(|error| {
            Failure::Unknown(format!("exchanging the key for a token: {error}"))
        })?;
        let request = self
            .http
            .request(method, url)
            .query(query)
            .bearer_auth(token.as_str());
        http::read(build(request).send().await, message).await
    }

    /// Gets `url` as `T`.
    async fn get<T: DeserializeOwned>(&self, url: &str, query: &[(&str, &str)]) -> Call<T> {
        self.call(Method::GET, url, query, |request| request).await
    }

    /// Posts `body` to `url` and reads the answer as `T`.
    async fn post<T: DeserializeOwned>(
        &self,
        url: &str,
        query: &[(&str, &str)],
        body: &Json,
    ) -> Call<T> {
        self.call(Method::POST, url, query, |request| request.json(body))
            .await
    }

    /// Deletes `url` and reads the answer as `T`.
    async fn delete<T: DeserializeOwned>(&self, url: &str, query: &[(&str, &str)]) -> Call<T> {
        self.call(Method::DELETE, url, query, |request| request)
            .await
    }

    /// Waits for `operation` within [`OPERATION`], and returns the id of its target, or the
    /// refusal its errors hold. A wait that fails leaves the operation's outcome unknown.
    async fn wait(&self, mut operation: Operation) -> Call<String> {
        let deadline = Instant::now() + OPERATION;
        while operation.status != "DONE" {
            if Instant::now() > deadline {
                return Err(Failure::Unknown(format!(
                    "operation {} unfinished after {} s",
                    operation.name,
                    OPERATION.as_secs()
                )));
            }
            let scope = match (&operation.zone, &operation.region) {
                (Some(zone), _) => format!("zones/{}", last(zone)),
                (None, Some(region)) => format!("regions/{}", last(region)),
                (None, None) => String::from("global"),
            };
            let url = self.compute(&format!("{scope}/operations/{}/wait", operation.name));
            let waited = self.call(Method::POST, &url, &[], |request| {
                request.json(&json!({})).timeout(WAIT)
            });
            operation = waited
                .await
                .map_err(|failure| Failure::Unknown(failure.message().to_owned()))?;
        }
        if let Some(error) = operation.error {
            let errors: Vec<String> = error
                .errors
                .iter()
                .map(|item| format!("{}: {}", item.code, item.message))
                .collect();
            return Err(Failure::Refused(errors.join("; ")));
        }
        Ok(operation.target_id.unwrap_or_default())
    }

    /// Sends a call that starts an operation, and waits for it.
    async fn operate(
        &self,
        method: Method,
        url: &str,
        request_id: Option<&str>,
        body: Option<&Json>,
    ) -> Call<String> {
        let query: Vec<(&str, &str)> = request_id.map(|id| ("requestId", id)).into_iter().collect();
        let operation: Operation = self
            .call(method, url, &query, |request| match body {
                Some(body) => request.json(body),
                None => request.header(CONTENT_LENGTH, 0),
            })
            .await?;
        self.wait(operation).await
    }

    /// Returns every page of the list at `url`, with `extra` in each page's query.
    async fn list<T: DeserializeOwned>(&self, url: &str, extra: &[(&str, &str)]) -> Call<Vec<T>> {
        let mut items = Vec::new();
        let mut token = None;
        loop {
            let mut query = vec![("maxResults", "500")];
            query.extend_from_slice(extra);
            query.extend(token.as_deref().map(|token| ("pageToken", token)));
            let page: Page<T> = self.get(url, &query).await?;
            items.extend(page.items);
            match page.next_page_token {
                Some(next) => token = Some(next),
                None => return Ok(items),
            }
        }
    }

    /// Returns every item of `field` in every scope of the aggregated list of `kind`.
    async fn aggregated<T: DeserializeOwned>(&self, kind: &str, field: &str) -> Call<Vec<T>> {
        let url = self.compute(&format!("aggregated/{kind}"));
        let mut items = Vec::new();
        let mut token = None;
        loop {
            let mut query = vec![("maxResults", "500"), ("returnPartialSuccess", "true")];
            query.extend(token.as_deref().map(|token| ("pageToken", token)));
            let page: Aggregated = self.get(&url, &query).await?;
            for scope in page.items.into_values() {
                if let Some(held) = scope.get(field) {
                    let held: Vec<T> = serde_json::from_value(held.clone()).map_err(|error| {
                        Failure::Unknown(format!("reading the {kind}: {error}"))
                    })?;
                    items.extend(held);
                }
            }
            match page.next_page_token {
                Some(next) => token = Some(next),
                None => return Ok(items),
            }
        }
    }

    /// Lists the instances, addresses and firewall rules of the project.
    pub(crate) async fn read(&self) -> Call<Vec<Listed>> {
        let firewalls = self.compute("global/firewalls");
        let (instances, addresses, firewalls) = futures_util::try_join!(
            self.aggregated::<ComputeInstance>("instances", "instances"),
            self.aggregated::<ComputeAddress>("addresses", "addresses"),
            self.list::<ComputeFirewall>(&firewalls, &[]),
        )?;
        let marked = |description: &Option<String>| {
            description.as_deref() == Some(self.mark.to_string().as_str())
        };
        let instances = instances.into_iter().map(|instance| {
            let disk = instance.disks.iter().find(|disk| disk.boot);
            let mut fields = Fields::from([
                (
                    String::from("machine-type"),
                    Json::from(last(&instance.machine_type)),
                ),
                (String::from("zone"), Json::from(last(&instance.zone))),
                (String::from("status"), Json::from(instance.status.clone())),
            ]);
            if let Some(size) = disk.and_then(|disk| disk.disk_size_gb.clone()) {
                fields.insert(String::from("boot-disk-size"), Json::from(size));
            }
            Listed {
                kind: ResourceKind::Google(Kind::Instance {
                    name: instance.name,
                }),
                id: instance.id,
                fields,
                marked: instance.labels.get(Mark::LABEL).map(String::as_str)
                    == Some(self.mark.label()),
            }
        });
        let addresses = addresses.into_iter().map(|address| Listed {
            marked: marked(&address.description),
            kind: ResourceKind::Google(Kind::Address {
                region: last(&address.region).to_owned(),
                name: address.name,
            }),
            id: address.id,
            fields: Fields::from([(String::from(ADDRESS), Json::from(address.address))]),
        });
        let firewalls = firewalls.into_iter().map(|firewall| {
            let all = firewall
                .allowed
                .iter()
                .any(|allowed| allowed["IPProtocol"] == "all")
                && firewall
                    .source_ranges
                    .iter()
                    .any(|range| range == "0.0.0.0/0");
            let ingress = if all { INGRESS_ALL } else { "another policy" };
            Listed {
                marked: marked(&firewall.description),
                kind: ResourceKind::Google(Kind::Firewall {
                    name: firewall.name,
                }),
                id: firewall.id,
                fields: Fields::from([(String::from(INGRESS), Json::from(ingress))]),
            }
        });
        Ok(instances.chain(addresses).chain(firewalls).collect())
    }

    /// Deletes every image and bucket of the project that bears the cluster's label: staging a
    /// run left. Returns what it deleted.
    pub(crate) async fn sweep(&self) -> Call<Vec<String>> {
        let filter = format!("labels.{}={}", Mark::LABEL, self.mark.label());
        let images: Vec<Labelled> = self
            .list(&self.compute("global/images"), &[("filter", &filter)])
            .await?;
        let mut deleted = Vec::new();
        let marked = |labelled: &Labelled| {
            labelled.labels.get(Mark::LABEL).map(String::as_str) == Some(self.mark.label())
        };
        for image in images.into_iter().filter(marked) {
            self.delete_image(&Image(image.name.clone())).await?;
            deleted.push(format!("image {}", image.name));
        }
        let url = format!("{}storage/v1/b", self.storage);
        let buckets: Vec<Labelled> = self.list(&url, &[("project", &self.project)]).await?;
        for bucket in buckets.into_iter().filter(marked) {
            self.delete_bucket(&bucket.name).await?;
            deleted.push(format!("bucket {}", bucket.name));
        }
        Ok(deleted)
    }

    /// Reserves the static address `name` in `region`, and returns its id and the address.
    pub(crate) async fn create_address(
        &self,
        region: &str,
        name: &str,
        request_id: &str,
    ) -> Call<(String, String)> {
        let url = self.compute(&format!("regions/{region}/addresses"));
        let body = json!({ "name": name, "description": self.mark.to_string() });
        let id = self
            .operate(Method::POST, &url, Some(request_id), Some(&body))
            .await?;
        let address: ComputeAddress = self
            .get(&format!("{url}/{name}"), &[])
            .await
            .map_err(|failure| Failure::Unknown(failure.message().to_owned()))?;
        Ok((id, address.address))
    }

    /// Releases the static address `name` in `region`.
    pub(crate) async fn delete_address(
        &self,
        region: &str,
        name: &str,
        request_id: &str,
    ) -> Call<String> {
        let url = self.compute(&format!("regions/{region}/addresses/{name}"));
        self.operate(Method::DELETE, &url, Some(request_id), None)
            .await
    }

    /// Creates the firewall rule `name`, passing all ingress to the instances tagged `name`.
    pub(crate) async fn create_firewall(&self, name: &str, request_id: &str) -> Call<String> {
        let url = self.compute("global/firewalls");
        let body = json!({
            "name": name,
            "description": self.mark.to_string(),
            "network": "global/networks/default",
            "direction": "INGRESS",
            "allowed": [{ "IPProtocol": "all" }],
            "sourceRanges": ["0.0.0.0/0"],
            "targetTags": [name],
        });
        self.operate(Method::POST, &url, Some(request_id), Some(&body))
            .await
    }

    /// Deletes the firewall rule `name`.
    pub(crate) async fn delete_firewall(&self, name: &str, request_id: &str) -> Call<String> {
        let url = self.compute(&format!("global/firewalls/{name}"));
        self.operate(Method::DELETE, &url, Some(request_id), None)
            .await
    }

    /// Stages the stamped disk at `raw` as an image named `image` in `region`: packs it into a
    /// temporary file beside it, uploads it to a bucket of a random name, makes the image, and
    /// deletes the upload, the bucket and the packed file. Returns the image, with each of the
    /// three whose deletion failed.
    pub(crate) async fn stage(
        &self,
        raw: &Path,
        image: &str,
        region: &str,
    ) -> (Call<Image>, Vec<String>) {
        let packed = raw.with_extension("tar.gz");
        let (from, to) = (raw.to_owned(), packed.clone());
        let packing = tokio::task::spawn_blocking(move || pack(&from, &to)).await;
        let mut left = Vec::new();
        let staged = match packing {
            Ok(Ok(())) => {
                let mut random = [0u8; 16];
                match getrandom::fill(&mut random) {
                    Ok(()) => {
                        let bucket = format!("belmont-{}", data_encoding::HEXLOWER.encode(&random));
                        let staged = self.upload(&packed, &bucket, image, region).await;
                        if let Err(failure) = self.delete_bucket(&bucket).await {
                            left.push(format!("the bucket {bucket}: {}", failure.message()));
                        }
                        staged
                    }
                    Err(error) => Err(Failure::Unknown(format!("a bucket's name: {error}"))),
                }
            }
            Ok(Err(error)) => Err(Failure::Unknown(format!("packing the image: {error}"))),
            Err(error) => Err(Failure::Unknown(format!("packing the image: {error}"))),
        };
        match tokio::fs::remove_file(&packed).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                left.push(format!("the packed image {}: {error}", packed.display()));
            }
            _ => {}
        }
        (staged, left)
    }

    /// Creates `bucket` in `region`, uploads `packed` to it, and makes the image `image` of it.
    async fn upload(&self, packed: &Path, bucket: &str, image: &str, region: &str) -> Call<Image> {
        let body = json!({
            "name": bucket,
            "location": region.to_uppercase(),
            "labels": { Mark::LABEL: self.mark.label() },
            "iamConfiguration": {
                "uniformBucketLevelAccess": { "enabled": true },
                "publicAccessPrevention": "enforced",
            },
            "softDeletePolicy": { "retentionDurationSeconds": "0" },
        });
        let buckets = format!("{}storage/v1/b", self.storage);
        let _: Json = self
            .post(&buckets, &[("project", self.project.as_str())], &body)
            .await?;
        let file = tokio::fs::File::open(packed)
            .await
            .map_err(|error| Failure::Unknown(format!("opening the packed image: {error}")))?;
        let length = file
            .metadata()
            .await
            .map_err(|error| Failure::Unknown(format!("reading the packed image: {error}")))?
            .len();
        let url = format!("{}upload/storage/v1/b/{bucket}/o", self.storage);
        let query = [("uploadType", "media"), ("name", OBJECT)];
        let _: Json = self
            .call(Method::POST, &url, &query, |request| {
                request
                    .header(CONTENT_TYPE, "application/gzip")
                    .header(CONTENT_LENGTH, length)
                    .body(reqwest::Body::from(file))
                    .timeout(UPLOAD)
            })
            .await?;
        let body = json!({
            "name": image,
            "labels": { Mark::LABEL: self.mark.label() },
            "rawDisk": { "source": format!("{}{bucket}/{OBJECT}", self.storage) },
            "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }],
        });
        self.operate(
            Method::POST,
            &self.compute("global/images"),
            None,
            Some(&body),
        )
        .await?;
        Ok(Image(image.to_owned()))
    }

    /// Deletes `bucket` and its object, and succeeds when neither exists.
    async fn delete_bucket(&self, bucket: &str) -> Call<()> {
        let url = format!("{}storage/v1/b/{bucket}", self.storage);
        let gone = |result: Call<Json>| match result {
            Err(Failure::Refused(message)) if message.starts_with("404") => Ok(()),
            result => result.map(drop),
        };
        gone(self.delete(&format!("{url}/o/{OBJECT}"), &[]).await)?;
        gone(self.delete(&url, &[]).await)
    }

    /// Deletes the image `image`.
    pub(crate) async fn delete_image(&self, image: &Image) -> Call<String> {
        let url = self.compute(&format!("global/images/{}", image.0));
        self.operate(Method::DELETE, &url, None, None).await
    }

    /// Creates the instance `name` of `instance` from `image`, tagged with its name, with the
    /// static address `address` or else an ephemeral one, and returns its id.
    pub(crate) async fn create_instance(
        &self,
        name: &str,
        instance: &Instance,
        image: &Image,
        address: Option<&str>,
        request_id: &str,
    ) -> Call<String> {
        let zone = &instance.zone;
        let mut access = json!({ "type": "ONE_TO_ONE_NAT", "name": "External NAT" });
        if let Some(address) = address {
            access["natIP"] = json!(address);
        }
        let body = json!({
            "name": name,
            "machineType": format!("zones/{zone}/machineTypes/{}", instance.machine_type),
            "labels": { Mark::LABEL: self.mark.label() },
            "tags": { "items": [name] },
            "disks": [{
                "boot": true,
                "autoDelete": true,
                "initializeParams": {
                    "sourceImage": format!("projects/{}/global/images/{}", self.project, image.0),
                    "diskSizeGb": instance.boot_disk_size.to_string(),
                    "diskType": format!("zones/{zone}/diskTypes/pd-standard"),
                },
            }],
            "networkInterfaces": [{
                "network": "global/networks/default",
                "accessConfigs": [access],
            }],
            "shieldedInstanceConfig": { "enableSecureBoot": false },
        });
        let url = self.compute(&format!("zones/{zone}/instances"));
        self.operate(Method::POST, &url, Some(request_id), Some(&body))
            .await
    }

    /// Sets the machine type of the instance `name` in `zone` and runs it: stops it, sets the
    /// type, starts it. Each step holds when repeated, so an instance a failure left stopped is
    /// finished by the next call. Returns its id.
    pub(crate) async fn set_machine_type(
        &self,
        zone: &str,
        name: &str,
        machine_type: &str,
        request_id: &str,
    ) -> Call<String> {
        let url = self.compute(&format!("zones/{zone}/instances/{name}"));
        let derived = |step: &str| request_id::derived(request_id, step);
        let stopped = |failure: Failure, step: &str| {
            Failure::Unknown(format!(
                "the instance is stopped; {step} failed: {}",
                failure.message()
            ))
        };
        self.operate(
            Method::POST,
            &format!("{url}/stop"),
            Some(&derived("stop")),
            None,
        )
        .await?;
        let body = json!({ "machineType": format!("zones/{zone}/machineTypes/{machine_type}") });
        self.operate(
            Method::POST,
            &format!("{url}/setMachineType"),
            Some(&derived("set")),
            Some(&body),
        )
        .await
        .map_err(|failure| stopped(failure, "setting the machine type"))?;
        self.operate(
            Method::POST,
            &format!("{url}/start"),
            Some(&derived("start")),
            None,
        )
        .await
        .map_err(|failure| stopped(failure, "starting it"))
    }

    /// Deletes the instance `name` in `zone`, and its disk.
    pub(crate) async fn delete_instance(
        &self,
        zone: &str,
        name: &str,
        request_id: &str,
    ) -> Call<String> {
        let url = self.compute(&format!("zones/{zone}/instances/{name}"));
        self.operate(Method::DELETE, &url, Some(request_id), None)
            .await
    }

    /// Returns the instance's first serial port's output.
    pub(crate) async fn serial_output(&self, zone: &str, name: &str) -> Call<String> {
        let url = self.compute(&format!("zones/{zone}/instances/{name}/serialPort"));
        let output: Json = self.get(&url, &[("port", "1")]).await?;
        Ok(output["contents"].as_str().unwrap_or_default().to_owned())
    }
}

/// Request ids of the operations one change makes.
mod request_id {
    /// Returns the request id of `step` of the change whose request id is `request_id`: the same
    /// UUID with its last twelve digits derived from the step.
    pub(super) fn derived(request_id: &str, step: &str) -> String {
        let digest = blake3::hash(format!("{request_id} {step}").as_bytes());
        let tail = data_encoding::HEXLOWER.encode(&digest.as_bytes()[..6]);
        format!("{}{tail}", &request_id[..request_id.len() - 12])
    }
}

/// Returns the message of a Google API error body: `<status>: <message>`.
fn message(body: &[u8]) -> Option<String> {
    let body: Json = serde_json::from_slice(body).ok()?;
    let error = &body["error"];
    let message = error["message"].as_str()?;
    Some(match error["status"].as_str() {
        Some(status) => format!("{status}: {message}"),
        None => message.to_owned(),
    })
}

/// Packs the raw disk at `raw` as Compute Engine imports one: `disk.raw`, padded with zeroes to
/// a whole number of GiB, alone in a GNU tarball compressed with gzip, written to a new file at
/// `packed` readable by its owner alone.
pub(crate) fn pack(raw: &Path, packed: &Path) -> io::Result<()> {
    let disk = fs_err::File::open(raw)?;
    let size = disk.metadata()?.len();
    let padded = size.div_ceil(GIB) * GIB;
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(packed)?;
    let mut tarball = tar::Builder::new(GzEncoder::new(output, Compression::fast()));
    let mut header = tar::Header::new_gnu();
    header.set_size(padded);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_entry_type(tar::EntryType::Regular);
    let contents = disk.chain(io::repeat(0).take(padded - size));
    tarball.append_data(&mut header, "disk.raw", contents)?;
    tarball.into_inner()?.finish()?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_is_the_zone_less_its_letter() {
        assert_eq!(region("us-west1-b"), Some("us-west1"));
        assert_eq!(
            region("australia-southeast1-a"),
            Some("australia-southeast1")
        );
        for zone in ["us-west1", "us-west1-bb", "west-B", "b"] {
            assert_eq!(region(zone), None, "{zone}");
        }
    }

    #[test]
    fn request_id_is_a_uuid_derived_from_the_offset() {
        let id = request_id(
            log::Offset::from(7),
            "google/012/instance/belmont-012-cloud",
        );
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_eq!(
            id,
            request_id(
                log::Offset::from(7),
                "google/012/instance/belmont-012-cloud"
            )
        );
        assert_ne!(
            id,
            request_id(
                log::Offset::from(8),
                "google/012/instance/belmont-012-cloud"
            )
        );
        let stop = request_id::derived(&id, "stop");
        assert_eq!(stop.len(), 36);
        assert_eq!(stop[..24], id[..24]);
        assert_ne!(stop, request_id::derived(&id, "start"));
    }

    // A packed image is one `disk.raw` of a whole number of GiB: the disk's bytes, then zeroes.
    #[test]
    fn a_packed_image_is_the_disk_padded_to_a_gibibyte() {
        let dir = tempfile::tempdir().expect("a directory");
        let raw = dir.path().join("disk.raw");
        fs_err::write(&raw, b"a disk").expect("the disk");
        let packed = dir.path().join("disk.tar.gz");
        pack(&raw, &packed).expect("packed");
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &fs_err::metadata(&packed)
                .expect("its metadata")
                .permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
        let file = fs_err::File::open(&packed).expect("the tarball");
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let mut entries = archive.entries().expect("its entries");
        let mut entry = entries.next().expect("one entry").expect("an entry");
        assert_eq!(entry.path().expect("a path").to_str(), Some("disk.raw"));
        assert_eq!(entry.header().size().expect("a size"), GIB);
        let mut start = [0u8; 8];
        entry.read_exact(&mut start).expect("its start");
        assert_eq!(&start, b"a disk\0\0");
        assert!(entries.next().is_none());
    }
}
