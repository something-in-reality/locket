//! `google`: Compute Engine's instances, static addresses and firewall rules, and the image an
//! instance boots, staged through a Cloud Storage bucket.
//!
//! An account is `providers/google/<account>/`, whose `default.toml` names the project. The
//! provider's token, `providers/google/token.secret`, is a service account's key as JSON. Compute
//! Engine is called through `google-cloud-compute-v1` and Cloud Storage through
//! `google-cloud-storage`, both authenticated by `google-cloud-auth`; TLS is rustls on ring.
//!
//! Every call that starts a Compute Engine operation carries a request id derived from its
//! record's offset, so the same call sent again is the same operation, and is awaited through the
//! crate's poller. Calls are made again after 429, 500, 502, 503, a 409 that names an operation
//! in progress and a 400 that names a resource not ready.

use std::fmt;
use std::fs::OpenOptions;
use std::io::{self, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::{Arc, Once};
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use google_cloud_auth::credentials::{Credentials, service_account};
use google_cloud_compute_v1::client::{Addresses, Disks, Firewalls, Images, Instances};
use google_cloud_compute_v1::model;
use google_cloud_gax::client_builder::ClientBuilder;
use google_cloud_gax::error::Error;
use google_cloud_gax::error::rpc::Code;
use google_cloud_gax::exponential_backoff::ExponentialBackoffBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use google_cloud_gax::polling_error_policy::{PollingErrorPolicy, PollingErrorPolicyExt};
use google_cloud_gax::polling_state::PollingState;
use google_cloud_gax::retry_policy::{RetryPolicy, RetryPolicyExt};
use google_cloud_gax::retry_result::RetryResult;
use google_cloud_gax::retry_state::RetryState;
use google_cloud_lro::Poller;
use google_cloud_storage::client::{Storage, StorageControl};
use google_cloud_storage::model::{Bucket, bucket};
use identity::Name;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::Mark;
use crate::http::{Call, Failure};
use crate::kind::{Effects, Exists, Info, Removal, Step};
use crate::plan::{Fields, Listed, Value};
use crate::provider::{self, Context, Done, Made, Provider};
use crate::record::Kind as ResourceKind;

/// The longest Compute Engine name.
pub(crate) const NAME_LENGTH: usize = 63;

/// The field an address holds the IPv4 address it reserves in, and an instance its external
/// address in.
pub(crate) const ADDRESS: &str = "address";

/// The field an instance's create takes its staged image in.
const IMAGE: &str = "image";

/// The field of a firewall rule's policy.
const INGRESS: &str = "ingress";

/// The policy of every firewall rule belmont creates.
const INGRESS_ALL: &str = "all; the host's firewall decides";

/// How long one operation, and the polling of an instance's status, has to finish: an image from
/// a few GiB takes minutes.
const OPERATION: Duration = Duration::from_mins(20);

/// How long a call is made again after a retryable failure.
const RETRY: Duration = Duration::from_mins(5);

/// How long a staging bucket has to be readable after it is created.
const BUCKET: Duration = Duration::from_mins(5);

/// How many times an operation that ends in "not ready" is begun again.
const NOT_READY: u32 = 5;

/// The object a packed image is uploaded as.
const OBJECT: &str = "disk.tar.gz";

/// The URL prefix of an object as an image's raw disk names it.
const STORAGE: &str = "https://storage.googleapis.com/";

/// The name of an instance's access configuration, its external address.
const NAT: &str = "External NAT";

/// The priority of every firewall rule belmont creates.
const PRIORITY: i32 = 1000;

/// A gibibyte: Compute Engine imports a raw disk whose size is a multiple of it.
const GIB: u64 = 1 << 30;

/// A Compute Engine resource, with the name the project tells it from its siblings by.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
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
    /// Returns whether `held`, the value of a field Compute Engine holds, agrees with `declared`: they
    /// are equal.
    pub(crate) fn agrees(&self, _: &str, held: Option<&Json>, declared: &Json) -> bool {
        held == Some(declared)
    }

    /// Returns what the plan and the pass know of the kind. An address is released, and kept
    /// while a record that may point at it can only be orphaned; an instance is deleted with its
    /// disk before its successor is created, and replaced for a new zone.
    pub(crate) fn info(&self) -> &'static Info {
        const ADDRESS_INFO: Info = Info {
            pointed_at_by: &[Step::DnsRecord],
            effects: Effects {
                remove: "releases the address",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Address)
        };
        const INSTANCE: Info = Info {
            exists: Exists::OnRequest(Removal::DeleteFirst),
            replaced_by: &["zone"],
            effects: Effects {
                update: Some("stops the instance, sets its machine type, and starts it"),
                replace: "deletes the instance and its disk, then creates it",
                remove: "deletes the instance and its disk",
            },
            ..Info::new(Step::Instance)
        };
        const FIREWALL: Info = Info::new(Step::Firewall);
        match self {
            Kind::Address { .. } => &ADDRESS_INFO,
            Kind::Instance { .. } => &INSTANCE,
            Kind::Firewall { .. } => &FIREWALL,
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

/// `providers/google/<account>/default.toml`.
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
    /// Returns the declared fields of the instance: its machine, that it runs, and `address`, the
    /// external address of its host's `hostname`.
    pub(crate) fn fields(&self, address: Option<Value>) -> Fields<Value> {
        let mut fields = Fields::from([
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
        ]);
        fields.extend(address.map(|address| (String::from(ADDRESS), address)));
        fields
    }
}

/// An instance's fields as its create and update take them: each declared field, the address
/// resolved, and the image staged for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Machine {
    machine_type: Option<String>,
    zone: Option<String>,
    boot_disk_size: Option<String>,
    address: Option<String>,
    image: Option<String>,
}

impl TryFrom<&Fields<Json>> for Machine {
    type Error = Failure;

    fn try_from(fields: &Fields<Json>) -> Call<Machine> {
        let object = Json::Object(fields.clone().into_iter().collect());
        serde_json::from_value(object)
            .map_err(|error| Failure::Refused(format!("an instance's fields: {error}")))
    }
}

impl Machine {
    /// Returns the field `value` of `name`, or a refusal when the fields lack it.
    fn required<'a>(value: Option<&'a String>, name: &str) -> Call<&'a str> {
        value
            .map(String::as_str)
            .ok_or_else(|| Failure::Refused(format!("an instance's fields lack `{name}`")))
    }

    /// Returns the boot disk's size in GB, when the fields hold it.
    fn boot_disk_size(&self) -> Call<Option<i64>> {
        self.boot_disk_size
            .as_deref()
            .map(|size| {
                size.parse().map_err(|_| {
                    Failure::Refused(format!("expected a boot disk size in GB, found `{size}`"))
                })
            })
            .transpose()
    }
}

/// Returns the declared fields of a firewall rule.
pub(crate) fn firewall_fields() -> Fields<Value> {
    Fields::from([(String::from(INGRESS), Value::Known(Json::from(INGRESS_ALL)))])
}

/// Returns the last segment of a resource's URL, which Compute Engine gives a zone, a region
/// and a machine type as.
fn last(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

/// Returns a UUID, version 4 in form, from the first 16 bytes of `hasher`.
fn uuid(hasher: &blake3::Hasher) -> String {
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

/// Returns a request id derived from `offset`, the record a change was begun with: a UUID,
/// version 4 in form, from BLAKE3 of the offset and the resource.
pub(crate) fn request_id(offset: log::Offset, resource: &str) -> String {
    let mut hasher = blake3::Hasher::new_derive_key("belmont 2026-11-19 compute request id");
    hasher.update(offset.to_string().as_bytes());
    hasher.update(resource.as_bytes());
    uuid(&hasher)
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

    /// Returns the request id of `step` on the staged image `image`.
    pub(super) fn image(image: &str, step: &str) -> String {
        let mut hasher = blake3::Hasher::new_derive_key("belmont 2026-11-30 image request id");
        hasher.update(image.as_bytes());
        hasher.update(step.as_bytes());
        super::uuid(&hasher)
    }
}

/// An image staged for an instance: its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Image(pub(crate) String);

/// Returns whether `error` is Google's answer that what the call names does not exist.
fn missing(error: &Error) -> bool {
    error.http_status_code() == Some(404)
        || error
            .status()
            .is_some_and(|status| status.code == Code::NotFound)
}

/// Returns whether a call that failed with `error` is made again.
fn transient(error: &Error) -> bool {
    if error.is_io() || error.is_transient_and_before_rpc() {
        return true;
    }
    let body = error
        .http_payload()
        .map(|payload| String::from_utf8_lossy(payload).into_owned())
        .unwrap_or_default();
    match error.http_status_code() {
        Some(429 | 500 | 502 | 503) => true,
        Some(409) => body.contains("operationInProgress"),
        Some(400) => body.contains("resourceNotReady"),
        Some(_) => false,
        None => error.status().is_some_and(|status| {
            matches!(
                status.code,
                Code::ResourceExhausted | Code::Internal | Code::Unavailable
            )
        }),
    }
}

/// Returns whether Google read `error`'s request and declined it.
fn refused(error: &Error) -> bool {
    if let Some(code) = error.http_status_code() {
        return (400..500).contains(&code);
    }
    error.status().is_some_and(|status| {
        matches!(
            status.code,
            Code::InvalidArgument
                | Code::NotFound
                | Code::AlreadyExists
                | Code::PermissionDenied
                | Code::Unauthenticated
                | Code::FailedPrecondition
                | Code::OutOfRange
                | Code::ResourceExhausted
        )
    })
}

/// Returns `error` as `<http status>: <status code>: <message>`, each part present.
fn describe(error: &Error) -> String {
    let http = error
        .http_status_code()
        .map(|code| format!("{code}: "))
        .unwrap_or_default();
    match error.status() {
        Some(status) => format!("{http}{}: {}", status.code.name(), status.message),
        None => format!("{http}{error}"),
    }
}

impl From<Error> for Failure {
    /// Returns a refusal for an answer that declined the request, and otherwise an unknown
    /// outcome.
    fn from(error: Error) -> Failure {
        let text = describe(&error);
        if refused(&error) {
            Failure::Refused(text)
        } else {
            Failure::Unknown(text)
        }
    }
}

/// Returns an unknown outcome for `error`: the call it follows has taken effect.
fn unknown(error: Error) -> Failure {
    Failure::Unknown(describe(&error))
}

/// Returns the id of `operation`'s target.
fn target(operation: &model::Operation) -> String {
    operation
        .target_id
        .map(|id| id.to_string())
        .unwrap_or_default()
}

/// Why an operation stopped.
#[derive(Debug)]
enum Stopped {
    /// A call, or the polling after it, failed.
    Call(Error),
    /// The operation finished with these errors.
    Operation(String),
}

impl From<Error> for Stopped {
    fn from(error: Error) -> Stopped {
        Stopped::Call(error)
    }
}

impl From<Stopped> for Failure {
    /// Returns the call's failure, or a refusal that holds the operation's errors.
    fn from(stopped: Stopped) -> Failure {
        match stopped {
            Stopped::Call(error) => error.into(),
            Stopped::Operation(text) => Failure::Refused(text),
        }
    }
}

/// Returns why a finished `operation` failed, as `<code>: <message>` of each of its errors, and
/// whether a resource it needs was not ready; or `None` when it succeeded. The poller returns a
/// finished operation whatever it holds.
fn failed(operation: &model::Operation) -> Option<(String, bool)> {
    let errors = operation
        .error
        .as_ref()
        .map(|error| error.errors.as_slice())
        .unwrap_or_default();
    let status = operation.http_error_status_code.filter(|code| *code >= 400);
    if errors.is_empty() && status.is_none() {
        return None;
    }
    let text = if errors.is_empty() {
        format!(
            "{}: {}",
            status.unwrap_or_default(),
            operation.http_error_message.as_deref().unwrap_or_default()
        )
    } else {
        errors
            .iter()
            .map(|error| {
                format!(
                    "{}: {}",
                    error.code.as_deref().unwrap_or("UNKNOWN"),
                    error.message.as_deref().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let not_ready = errors
        .iter()
        .any(|error| error.code.as_deref() == Some("RESOURCE_NOT_READY"));
    Some((text, not_ready))
}

/// Returns the result of a delete: the target's id, or nothing when the target was not there.
fn deleted(result: Result<model::Operation, Stopped>) -> Call<String> {
    match result {
        Ok(operation) => Ok(target(&operation)),
        Err(Stopped::Call(error)) if missing(&error) => Ok(String::new()),
        Err(stopped) => Err(stopped.into()),
    }
}

/// The policy that makes a call again after a transient failure.
#[derive(Debug, Clone, Copy)]
struct Retries;

impl RetryPolicy for Retries {
    fn on_error(&self, _state: &RetryState, error: Error) -> RetryResult {
        if transient(&error) {
            RetryResult::Continue(error)
        } else {
            RetryResult::Permanent(error)
        }
    }
}

/// The policy that polls an operation again after a transient failure or an operation not yet
/// visible. A poll that fails otherwise leaves the operation's outcome unknown.
#[derive(Debug, Clone, Copy)]
struct Polls;

impl PollingErrorPolicy for Polls {
    fn on_error(&self, _state: &PollingState, error: Error) -> RetryResult {
        if transient(&error) || missing(&error) {
            RetryResult::Continue(error)
        } else {
            RetryResult::Permanent(Error::exhausted(format!(
                "polling the operation: {}",
                describe(&error)
            )))
        }
    }
}

/// How fast a client retries, polls and waits.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pace {
    /// The first delay before a failed call is made again.
    retry: Duration,
    /// The first delay before an operation is polled again.
    poll: Duration,
    /// The delay between reads of an instance's status.
    status: Duration,
    /// The delay between reads of a new bucket.
    bucket: Duration,
    /// The delay before an operation that ended "not ready" is begun again.
    again: Duration,
}

impl Pace {
    /// The pace against Google.
    const GOOGLE: Pace = Pace {
        retry: Duration::from_secs(1),
        poll: Duration::from_secs(2),
        status: Duration::from_secs(5),
        bucket: Duration::from_secs(2),
        again: Duration::from_secs(10),
    };
}

/// Where a client reaches Google: every service's own endpoint, or the loopback of a test.
#[derive(Debug, Clone)]
pub(crate) struct Route {
    /// Compute Engine's endpoint.
    compute: Option<String>,
    /// Cloud Storage's endpoint for objects.
    storage: Option<String>,
    /// The client of Cloud Storage's bucket calls, which are gRPC.
    buckets: Option<StorageControl>,
    /// The pace.
    pace: Pace,
}

impl Route {
    /// Returns Google's own endpoints.
    fn google() -> Route {
        Route {
            compute: None,
            storage: None,
            buckets: None,
            pace: Pace::GOOGLE,
        }
    }

    /// Returns the endpoints at `compute` and `storage`, with `buckets` for the bucket calls and
    /// a pace of milliseconds.
    #[cfg(test)]
    pub(crate) fn loopback(compute: &str, storage: &str, buckets: StorageControl) -> Route {
        let tick = Duration::from_millis(5);
        Route {
            compute: Some(compute.to_owned()),
            storage: Some(storage.to_owned()),
            buckets: Some(buckets),
            pace: Pace {
                retry: tick,
                poll: tick,
                status: tick,
                bucket: tick,
                again: tick,
            },
        }
    }
}

/// Installs ring as rustls's default crypto provider once: the clients and the key's signing
/// take it.
fn install_ring() {
    static RING: Once = Once::new();
    RING.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// The clients of one account's services.
struct Services {
    instances: Instances,
    images: Images,
    addresses: Addresses,
    firewalls: Firewalls,
    disks: Disks,
    buckets: StorageControl,
    objects: Storage,
}

/// One account's client state.
struct Inner {
    project: String,
    mark: Mark,
    credentials: Credentials,
    route: Route,
    services: OnceCell<Services>,
}

/// One account's client: the project, the credentials, and the cluster's mark.
#[derive(Clone)]
pub(crate) struct Client(Arc<Inner>);

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("google::Client")
            .field("project", &self.0.project)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Returns the client of `account`, authenticated by the service account key `key`, marking
    /// what it creates with `mark`.
    ///
    /// # Errors
    ///
    /// Why `key` is not a service account's key as JSON.
    pub(crate) fn new(account: &Account, key: &str, mark: Mark) -> Result<Client, String> {
        install_ring();
        let key: Json = serde_json::from_str(key)
            .map_err(|_| String::from("expected a service account's key as JSON"))?;
        let credentials = service_account::Builder::new(key)
            .build()
            .map_err(|error| format!("expected a service account's key: {error}"))?;
        Ok(Client::at(account, credentials, mark, Route::google()))
    }

    /// Returns the client of `account` with `credentials`, reaching Google by `route`.
    pub(crate) fn at(
        account: &Account,
        credentials: Credentials,
        mark: Mark,
        route: Route,
    ) -> Client {
        Client(Arc::new(Inner {
            project: account.project.clone(),
            mark,
            credentials,
            route,
            services: OnceCell::new(),
        }))
    }

    /// Returns `builder` with the credentials, the retry set and the polling of every service.
    fn configure<F, Cr>(&self, builder: ClientBuilder<F, Cr>) -> ClientBuilder<F, Cr>
    where
        Credentials: Into<Cr>,
    {
        let pace = self.0.route.pace;
        let retry = ExponentialBackoffBuilder::new()
            .with_initial_delay(pace.retry)
            .with_maximum_delay(Duration::from_secs(30))
            .clamp();
        let poll = ExponentialBackoffBuilder::new()
            .with_initial_delay(pace.poll)
            .with_maximum_delay(Duration::from_secs(10).max(pace.poll))
            .clamp();
        let builder = builder
            .with_credentials(self.0.credentials.clone())
            .with_retry_policy(RetryPolicyExt::with_time_limit(Retries, RETRY))
            .with_backoff_policy(retry)
            .with_polling_error_policy(PollingErrorPolicyExt::with_time_limit(Polls, OPERATION))
            .with_polling_backoff_policy(poll);
        match &self.0.route.compute {
            Some(endpoint) => builder.with_endpoint(endpoint.clone()),
            None => builder,
        }
    }

    /// Builds the clients of the account's services.
    async fn build(&self) -> Call<Services> {
        install_ring();
        let built = |error: google_cloud_gax::client_builder::Error| {
            Failure::Unknown(format!("building the Google client: {error}"))
        };
        let route = &self.0.route;
        let buckets = match &route.buckets {
            Some(buckets) => buckets.clone(),
            None => self
                .configure(StorageControl::builder())
                .build()
                .await
                .map_err(built)?,
        };
        let mut objects = Storage::builder()
            .with_credentials(self.0.credentials.clone())
            .with_retry_policy(RetryPolicyExt::with_time_limit(Retries, RETRY))
            .with_resumable_upload_threshold(0_usize);
        if let Some(endpoint) = &route.storage {
            objects = objects.with_endpoint(endpoint.clone());
        }
        Ok(Services {
            instances: self
                .configure(Instances::builder())
                .build()
                .await
                .map_err(built)?,
            images: self
                .configure(Images::builder())
                .build()
                .await
                .map_err(built)?,
            addresses: self
                .configure(Addresses::builder())
                .build()
                .await
                .map_err(built)?,
            firewalls: self
                .configure(Firewalls::builder())
                .build()
                .await
                .map_err(built)?,
            disks: self
                .configure(Disks::builder())
                .build()
                .await
                .map_err(built)?,
            buckets,
            objects: objects.build().await.map_err(built)?,
        })
    }

    /// Returns the account's clients, built on first use.
    async fn services(&self) -> Call<&Services> {
        self.0.services.get_or_try_init(|| self.build()).await
    }

    /// Returns the label of the cluster's mark.
    fn label(&self) -> &str {
        self.0.mark.label()
    }

    /// Returns the bucket resource name of `bucket`.
    fn bucket_name(bucket: &str) -> String {
        format!("projects/_/buckets/{bucket}")
    }

    /// Starts the operation `start` makes with a request id, and awaits it with the crate's
    /// poller. An operation that ends because a resource was not ready is begun again, under a
    /// request id derived from the attempt.
    async fn operate<P>(
        &self,
        request_id: &str,
        start: impl Fn(&str) -> P,
    ) -> Result<model::Operation, Stopped>
    where
        P: Poller<model::Operation, model::Operation>,
    {
        let mut attempt = 0;
        loop {
            let id = match attempt {
                0 => request_id.to_owned(),
                attempt => request_id::derived(request_id, &format!("again {attempt}")),
            };
            let operation = start(&id).until_done().await?;
            match failed(&operation) {
                None => return Ok(operation),
                Some((_, true)) if attempt < NOT_READY => {
                    attempt += 1;
                    tokio::time::sleep(self.0.route.pace.again).await;
                }
                Some((text, _)) => return Err(Stopped::Operation(text)),
            }
        }
    }

    /// Returns the instance `name` of `zone`.
    async fn instance(&self, zone: &str, name: &str) -> Call<model::Instance> {
        let services = self.services().await?;
        Ok(services
            .instances
            .get()
            .set_project(&self.0.project)
            .set_zone(zone)
            .set_instance(name)
            .send()
            .await?)
    }

    /// Reads the instance `name` of `zone` until it runs, and returns its id.
    async fn running(&self, zone: &str, name: &str) -> Call<String> {
        let deadline = Instant::now() + OPERATION;
        loop {
            let instance = self.instance(zone, name).await?;
            if instance.status == Some(model::instance::Status::Running) {
                return Ok(instance.id.unwrap_or_default().to_string());
            }
            if Instant::now() > deadline {
                let status = instance.status.as_ref().and_then(|status| status.name());
                return Err(Failure::Unknown(format!(
                    "the instance is {} after {} s",
                    status.unwrap_or("of no status"),
                    OPERATION.as_secs()
                )));
            }
            tokio::time::sleep(self.0.route.pace.status).await;
        }
    }

    /// Lists the instances, addresses and firewall rules of the project.
    async fn list(&self) -> Call<Vec<Listed>> {
        let services = self.services().await?;
        let project = &self.0.project;
        let (instances, addresses, firewalls) = futures_util::try_join!(
            async {
                let mut found = Vec::new();
                let mut items = services
                    .instances
                    .aggregated_list()
                    .set_project(project)
                    .by_item();
                while let Some(item) = items.next().await {
                    found.extend(item?.1.instances);
                }
                Ok::<_, Failure>(found)
            },
            async {
                let mut found = Vec::new();
                let mut items = services
                    .addresses
                    .aggregated_list()
                    .set_project(project)
                    .by_item();
                while let Some(item) = items.next().await {
                    found.extend(item?.1.addresses);
                }
                Ok::<_, Failure>(found)
            },
            async {
                let mut found = Vec::new();
                let mut items = services.firewalls.list().set_project(project).by_item();
                while let Some(item) = items.next().await {
                    found.push(item?);
                }
                Ok::<_, Failure>(found)
            },
        )?;
        let label = self.label();
        let bears = |labels: &std::collections::HashMap<String, String>| {
            labels.get(Mark::LABEL).map(String::as_str) == Some(label)
        };
        let marked = |description: &Option<String>| {
            description.as_deref() == Some(self.0.mark.to_string().as_str())
        };
        let instances = instances.into_iter().map(|instance| {
            let disk = instance.disks.iter().find(|disk| disk.boot == Some(true));
            let status = instance.status.as_ref().and_then(|status| status.name());
            let mut fields = Fields::from([
                (
                    String::from("machine-type"),
                    Json::from(last(instance.machine_type.as_deref().unwrap_or_default())),
                ),
                (
                    String::from("zone"),
                    Json::from(last(instance.zone.as_deref().unwrap_or_default())),
                ),
                (
                    String::from("status"),
                    Json::from(status.unwrap_or_default()),
                ),
            ]);
            if let Some(size) = disk.and_then(|disk| disk.disk_size_gb) {
                fields.insert(String::from("boot-disk-size"), Json::from(size.to_string()));
            }
            let external = instance
                .network_interfaces
                .iter()
                .flat_map(|interface| &interface.access_configs)
                .find_map(|access| access.nat_ip.clone());
            fields.extend(external.map(|address| (String::from(ADDRESS), Json::from(address))));
            Listed {
                kind: ResourceKind::Google(Kind::Instance {
                    name: instance.name.clone().unwrap_or_default(),
                }),
                id: instance.id.unwrap_or_default().to_string(),
                fields,
                marked: bears(&instance.labels),
            }
        });
        let addresses = addresses.into_iter().map(|address| Listed {
            marked: bears(&address.labels),
            kind: ResourceKind::Google(Kind::Address {
                region: last(address.region.as_deref().unwrap_or_default()).to_owned(),
                name: address.name.clone().unwrap_or_default(),
            }),
            id: address.id.unwrap_or_default().to_string(),
            fields: Fields::from([(
                String::from(ADDRESS),
                Json::from(address.address.clone().unwrap_or_default()),
            )]),
        });
        let firewalls = firewalls.into_iter().map(|firewall| {
            let all = firewall.allowed.iter().any(|allowed| {
                allowed
                    .ip_protocol
                    .as_deref()
                    .is_some_and(|protocol| protocol.eq_ignore_ascii_case("all"))
            }) && firewall
                .source_ranges
                .iter()
                .any(|range| range == "0.0.0.0/0");
            let ingress = if all { INGRESS_ALL } else { "another policy" };
            Listed {
                marked: marked(&firewall.description),
                kind: ResourceKind::Google(Kind::Firewall {
                    name: firewall.name.clone().unwrap_or_default(),
                }),
                id: firewall.id.unwrap_or_default().to_string(),
                fields: Fields::from([(String::from(INGRESS), Json::from(ingress))]),
            }
        });
        Ok(instances.chain(addresses).chain(firewalls).collect())
    }

    /// Deletes every image and bucket of the project that bears the cluster's label: staging a
    /// run left. Returns what it deleted.
    async fn sweep_staging(&self) -> Call<Vec<String>> {
        let services = self.services().await?;
        let project = &self.0.project;
        let label = self.label();
        let bears = |labels: &std::collections::HashMap<String, String>| {
            labels.get(Mark::LABEL).map(String::as_str) == Some(label)
        };
        let filter = format!("labels.{}={label}", Mark::LABEL);
        let mut images = Vec::new();
        let mut items = services
            .images
            .list()
            .set_project(project)
            .set_filter(filter)
            .by_item();
        while let Some(item) = items.next().await {
            let image = item?;
            if bears(&image.labels) {
                images.push(image.name.unwrap_or_default());
            }
        }
        let mut buckets = Vec::new();
        let mut items = services
            .buckets
            .list_buckets()
            .set_parent(format!("projects/{project}"))
            .by_item();
        while let Some(item) = items.next().await {
            let bucket = item?;
            if bears(&bucket.labels) {
                buckets.push(last(&bucket.name).to_owned());
            }
        }
        let mut swept = Vec::new();
        for image in images {
            self.delete_image(&Image(image.clone())).await?;
            swept.push(format!("image {image}"));
        }
        for bucket in buckets {
            self.delete_bucket(&bucket).await?;
            swept.push(format!("bucket {bucket}"));
        }
        Ok(swept)
    }

    /// Reserves the static address `name` in `region`, labels it with the cluster's mark, and
    /// returns its id with the address assigned.
    async fn create_address(&self, region: &str, name: &str, request_id: &str) -> Call<Done> {
        let services = self.services().await?;
        let body = model::Address::new().set_name(name);
        self.operate(request_id, |id| {
            services
                .addresses
                .insert()
                .set_project(&self.0.project)
                .set_region(region)
                .set_request_id(id)
                .set_body(body.clone())
                .poller()
        })
        .await?;
        let address = self
            .label_address(region, name, &request_id::derived(request_id, "labels"))
            .await?;
        Ok(Done {
            id: address.id.unwrap_or_default().to_string(),
            assigned: Fields::from([(
                String::from(ADDRESS),
                Json::from(address.address.unwrap_or_default()),
            )]),
        })
    }

    /// Adds the cluster's mark to the labels of the static address `name` in `region`, and
    /// returns the address as read before.
    async fn label_address(
        &self,
        region: &str,
        name: &str,
        request_id: &str,
    ) -> Call<model::Address> {
        let services = self.services().await?;
        let project = &self.0.project;
        let address = services
            .addresses
            .get()
            .set_project(project)
            .set_region(region)
            .set_address(name)
            .send()
            .await
            .map_err(unknown)?;
        let labels = model::RegionSetLabelsRequest::new()
            .set_or_clear_label_fingerprint(address.label_fingerprint.clone())
            .set_labels(self.labels(&address.labels));
        self.operate(request_id, |id| {
            services
                .addresses
                .set_labels()
                .set_project(project)
                .set_region(region)
                .set_resource(name)
                .set_request_id(id)
                .set_body(labels.clone())
                .poller()
        })
        .await?;
        Ok(address)
    }

    /// Adds the cluster's mark to the labels of the instance `name` in `zone`, and returns its
    /// id.
    async fn label_instance(&self, zone: &str, name: &str, request_id: &str) -> Call<String> {
        let services = self.services().await?;
        let instance = self.instance(zone, name).await?;
        let labels = model::InstancesSetLabelsRequest::new()
            .set_or_clear_label_fingerprint(instance.label_fingerprint.clone())
            .set_labels(self.labels(&instance.labels));
        self.operate(request_id, |id| {
            services
                .instances
                .set_labels()
                .set_project(&self.0.project)
                .set_zone(zone)
                .set_instance(name)
                .set_request_id(id)
                .set_body(labels.clone())
                .poller()
        })
        .await?;
        Ok(instance.id.unwrap_or_default().to_string())
    }

    /// Writes the cluster's mark as the description of the firewall rule `name`, and returns its
    /// id.
    async fn describe_firewall(&self, name: &str, request_id: &str) -> Call<String> {
        let services = self.services().await?;
        let body = model::Firewall::new().set_description(self.0.mark.to_string());
        let operation = self
            .operate(request_id, |id| {
                services
                    .firewalls
                    .patch()
                    .set_project(&self.0.project)
                    .set_firewall(name)
                    .set_request_id(id)
                    .set_body(body.clone())
                    .poller()
            })
            .await?;
        Ok(target(&operation))
    }

    /// Returns `held`, a resource's labels, with the cluster's mark among them.
    fn labels(
        &self,
        held: &std::collections::HashMap<String, String>,
    ) -> std::collections::HashMap<String, String> {
        let mut labels = held.clone();
        labels.insert(String::from(Mark::LABEL), self.label().to_owned());
        labels
    }

    /// Releases the static address `name` in `region`, and succeeds when it is not there.
    async fn delete_address(&self, region: &str, name: &str, request_id: &str) -> Call<String> {
        let services = self.services().await?;
        deleted(
            self.operate(request_id, |id| {
                services
                    .addresses
                    .delete()
                    .set_project(&self.0.project)
                    .set_region(region)
                    .set_address(name)
                    .set_request_id(id)
                    .poller()
            })
            .await,
        )
    }

    /// Creates the firewall rule `name`, passing all ingress to the instances tagged `name`.
    async fn create_firewall(&self, name: &str, request_id: &str) -> Call<String> {
        let services = self.services().await?;
        let body = model::Firewall::new()
            .set_name(name)
            .set_description(self.0.mark.to_string())
            .set_network("global/networks/default")
            .set_direction(model::firewall::Direction::Ingress)
            .set_priority(PRIORITY)
            .set_allowed([model::firewall::Allowed::new().set_ip_protocol("all")])
            .set_source_ranges(["0.0.0.0/0"])
            .set_target_tags([name]);
        let operation = self
            .operate(request_id, |id| {
                services
                    .firewalls
                    .insert()
                    .set_project(&self.0.project)
                    .set_request_id(id)
                    .set_body(body.clone())
                    .poller()
            })
            .await?;
        Ok(target(&operation))
    }

    /// Deletes the firewall rule `name`, and succeeds when it is not there.
    async fn delete_firewall(&self, name: &str, request_id: &str) -> Call<String> {
        let services = self.services().await?;
        deleted(
            self.operate(request_id, |id| {
                services
                    .firewalls
                    .delete()
                    .set_project(&self.0.project)
                    .set_firewall(name)
                    .set_request_id(id)
                    .poller()
            })
            .await,
        )
    }

    /// Stages the stamped disk at `raw` as an image named `image` in `region`: packs it into a
    /// temporary file beside it, uploads it to a bucket of a random name, makes the image, and
    /// deletes the upload, the bucket and the packed file. Returns the image, with each of the
    /// three whose deletion failed.
    async fn stage(&self, raw: &Path, image: &str, region: &str) -> (Call<Image>, Vec<String>) {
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

    /// Creates `bucket` in `region`, waits until it is readable, uploads `packed` to it, and
    /// makes the image `image` of it.
    async fn upload(&self, packed: &Path, bucket: &str, image: &str, region: &str) -> Call<Image> {
        let services = self.services().await?;
        let created = Bucket::new()
            .set_project(format!("projects/{}", self.0.project))
            .set_location(region.to_uppercase())
            .set_labels([(Mark::LABEL, self.label())])
            .set_iam_config(
                bucket::IamConfig::new()
                    .set_uniform_bucket_level_access(
                        bucket::iam_config::UniformBucketLevelAccess::new().set_enabled(true),
                    )
                    .set_public_access_prevention("enforced"),
            )
            .set_soft_delete_policy(
                bucket::SoftDeletePolicy::new()
                    .set_retention_duration(google_cloud_wkt::Duration::default()),
            );
        services
            .buckets
            .create_bucket()
            .set_parent("projects/_")
            .set_bucket_id(bucket)
            .set_bucket(created)
            .send()
            .await?;
        self.readable(services, bucket).await?;
        let file = tokio::fs::File::open(packed)
            .await
            .map_err(|error| Failure::Unknown(format!("opening the packed image: {error}")))?;
        services
            .objects
            .write_object(Client::bucket_name(bucket), OBJECT, file)
            .set_content_type("application/gzip")
            .send_unbuffered()
            .await?;
        let body = model::Image::new()
            .set_name(image)
            .set_labels([(Mark::LABEL, self.label())])
            .set_raw_disk(
                model::image::RawDisk::new()
                    .set_source(format!("{STORAGE}{bucket}/{OBJECT}"))
                    .set_container_type(model::image::raw_disk::ContainerType::Tar),
            )
            .set_guest_os_features([model::GuestOsFeature::new()
                .set_type(model::guest_os_feature::Type::UefiCompatible)]);
        self.operate(&request_id::image(image, "insert"), |id| {
            services
                .images
                .insert()
                .set_project(&self.0.project)
                .set_request_id(id)
                .set_body(body.clone())
                .poller()
        })
        .await?;
        Ok(Image(image.to_owned()))
    }

    /// Reads `bucket` until it exists: a bucket may answer 404 for a while after its creation.
    async fn readable(&self, services: &Services, bucket: &str) -> Call<()> {
        let deadline = Instant::now() + BUCKET;
        loop {
            let read = services
                .buckets
                .get_bucket()
                .set_name(Client::bucket_name(bucket))
                .send()
                .await;
            match read {
                Ok(_) => return Ok(()),
                Err(error) if missing(&error) && Instant::now() < deadline => {
                    tokio::time::sleep(self.0.route.pace.bucket).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Deletes `bucket` and its object, and succeeds when neither exists.
    async fn delete_bucket(&self, bucket: &str) -> Call<()> {
        let services = self.services().await?;
        let gone = |result: google_cloud_gax::Result<()>| match result {
            Err(error) if !missing(&error) => Err(Failure::from(error)),
            _ => Ok(()),
        };
        gone(
            services
                .buckets
                .delete_object()
                .set_bucket(Client::bucket_name(bucket))
                .set_object(OBJECT)
                .send()
                .await,
        )?;
        gone(
            services
                .buckets
                .delete_bucket()
                .set_name(Client::bucket_name(bucket))
                .send()
                .await,
        )
    }

    /// Deletes the image `image`, and succeeds when it is not there.
    async fn delete_image(&self, image: &Image) -> Call<String> {
        let services = self.services().await?;
        deleted(
            self.operate(&request_id::image(&image.0, "delete"), |id| {
                services
                    .images
                    .delete()
                    .set_project(&self.0.project)
                    .set_image(&image.0)
                    .set_request_id(id)
                    .poller()
            })
            .await,
        )
    }

    /// Creates the instance `name` of `machine` from its staged image, tagged with its name, with
    /// its static address or else an ephemeral one, waits until it runs, and returns its id.
    async fn create_instance(
        &self,
        name: &str,
        machine: &Machine,
        request_id: &str,
    ) -> Call<String> {
        let services = self.services().await?;
        let zone = Machine::required(machine.zone.as_ref(), "zone")?;
        let machine_type = Machine::required(machine.machine_type.as_ref(), "machine-type")?;
        let image = Machine::required(machine.image.as_ref(), IMAGE)?;
        let size = machine.boot_disk_size()?.ok_or_else(|| {
            Failure::Refused(String::from("an instance's fields lack `boot-disk-size`"))
        })?;
        let project = &self.0.project;
        let access = model::AccessConfig::new()
            .set_type(model::access_config::Type::OneToOneNat)
            .set_name(NAT)
            .set_or_clear_nat_ip(machine.address.as_deref());
        let body = model::Instance::new()
            .set_name(name)
            .set_machine_type(format!("zones/{zone}/machineTypes/{machine_type}"))
            .set_labels([(Mark::LABEL, self.label())])
            .set_tags(model::Tags::new().set_items([name]))
            .set_disks([model::AttachedDisk::new()
                .set_boot(true)
                .set_auto_delete(true)
                .set_initialize_params(
                    model::AttachedDiskInitializeParams::new()
                        .set_source_image(format!("projects/{project}/global/images/{image}"))
                        .set_disk_size_gb(size)
                        .set_disk_type(format!("zones/{zone}/diskTypes/pd-standard")),
                )])
            .set_network_interfaces([model::NetworkInterface::new()
                .set_network("global/networks/default")
                .set_access_configs([access])])
            .set_shielded_instance_config(
                model::ShieldedInstanceConfig::new().set_enable_secure_boot(false),
            );
        self.operate(request_id, |id| {
            services
                .instances
                .insert()
                .set_project(project)
                .set_zone(zone)
                .set_request_id(id)
                .set_body(body.clone())
                .poller()
        })
        .await?;
        self.running(zone, name).await
    }

    /// Brings the instance `name` in `zone` to the fields `machine` holds and runs it: grows its
    /// boot disk in place, when its machine type differs stops it, sets the type and starts it, and
    /// for a new external address replaces its access configuration with one at the address. Each
    /// step holds when repeated, so an instance a failure left stopped is finished by the next
    /// call. Returns its id.
    async fn update_instance(
        &self,
        zone: &str,
        name: &str,
        machine: &Machine,
        request_id: &str,
    ) -> Call<String> {
        let services = self.services().await?;
        let project = &self.0.project;
        let current = self.instance(zone, name).await?;
        let derived = |step: &str| request_id::derived(request_id, step);
        let boot = current.disks.iter().find(|disk| disk.boot == Some(true));
        if let (Some(boot), Some(wanted)) = (boot, machine.boot_disk_size()?) {
            let held = boot.disk_size_gb.unwrap_or_default();
            if wanted < held {
                return Err(Failure::Refused(format!(
                    "the boot disk holds {held} GB and does not shrink to {wanted} GB"
                )));
            }
            if wanted > held {
                let disk = last(boot.source.as_deref().unwrap_or(name));
                let body = model::DisksResizeRequest::new().set_size_gb(wanted);
                self.operate(&derived("resize"), |id| {
                    services
                        .disks
                        .resize()
                        .set_project(project)
                        .set_zone(zone)
                        .set_disk(disk)
                        .set_request_id(id)
                        .set_body(body.clone())
                        .poller()
                })
                .await?;
            }
        }
        let held = last(current.machine_type.as_deref().unwrap_or_default());
        let retyped = machine
            .machine_type
            .as_deref()
            .filter(|machine_type| *machine_type != held);
        let stopped = |reason: Stopped, step: &str| {
            let failure = Failure::from(reason);
            Failure::Unknown(format!(
                "the instance is stopped; {step} failed: {}",
                failure.message()
            ))
        };
        if let Some(machine_type) = retyped {
            self.operate(&derived("stop"), |id| {
                services
                    .instances
                    .stop()
                    .set_project(project)
                    .set_zone(zone)
                    .set_instance(name)
                    .set_request_id(id)
                    .poller()
            })
            .await?;
            let body = model::InstancesSetMachineTypeRequest::new()
                .set_machine_type(format!("zones/{zone}/machineTypes/{machine_type}"));
            self.operate(&derived("set"), |id| {
                services
                    .instances
                    .set_machine_type()
                    .set_project(project)
                    .set_zone(zone)
                    .set_instance(name)
                    .set_request_id(id)
                    .set_body(body.clone())
                    .poller()
            })
            .await
            .map_err(|error| stopped(error, "setting the machine type"))?;
        }
        if retyped.is_some() || current.status != Some(model::instance::Status::Running) {
            self.operate(&derived("start"), |id| {
                services
                    .instances
                    .start()
                    .set_project(project)
                    .set_zone(zone)
                    .set_instance(name)
                    .set_request_id(id)
                    .poller()
            })
            .await
            .map_err(|error| stopped(error, "starting it"))?;
        }
        if let Some(address) = machine.address.as_deref() {
            let interface = current.network_interfaces.first();
            let nic = interface
                .and_then(|interface| interface.name.clone())
                .unwrap_or_else(|| String::from("nic0"));
            if let Some(held) = interface.and_then(|interface| interface.access_configs.first()) {
                let config = held.name.as_deref().unwrap_or(NAT);
                self.operate(&derived("unaddress"), |id| {
                    services
                        .instances
                        .delete_access_config()
                        .set_project(project)
                        .set_zone(zone)
                        .set_instance(name)
                        .set_access_config(config)
                        .set_network_interface(&nic)
                        .set_request_id(id)
                        .poller()
                })
                .await?;
            }
            let access = model::AccessConfig::new()
                .set_type(model::access_config::Type::OneToOneNat)
                .set_name(NAT)
                .set_nat_ip(address);
            self.operate(&derived("address"), |id| {
                services
                    .instances
                    .add_access_config()
                    .set_project(project)
                    .set_zone(zone)
                    .set_instance(name)
                    .set_network_interface(&nic)
                    .set_request_id(id)
                    .set_body(access.clone())
                    .poller()
            })
            .await
            .map_err(|error| {
                let failure = Failure::from(error);
                Failure::Unknown(format!(
                    "the instance has no external address; adding {address} failed: {}",
                    failure.message()
                ))
            })?;
        }
        self.running(zone, name).await
    }

    /// Deletes the instance `name` in `zone`, and its disk.
    async fn delete_instance(&self, zone: &str, name: &str, request_id: &str) -> Call<String> {
        let services = self.services().await?;
        let operation = self
            .operate(request_id, |id| {
                services
                    .instances
                    .delete()
                    .set_project(&self.0.project)
                    .set_zone(zone)
                    .set_instance(name)
                    .set_request_id(id)
                    .poller()
            })
            .await?;
        Ok(target(&operation))
    }

    /// Returns the first serial port's output of the instance `name` in `zone`.
    async fn serial_port(&self, zone: &str, name: &str) -> Call<String> {
        let services = self.services().await?;
        let output = services
            .instances
            .get_serial_port_output()
            .set_project(&self.0.project)
            .set_zone(zone)
            .set_instance(name)
            .set_port(1)
            .send()
            .await?;
        Ok(output.contents.unwrap_or_default())
    }
}

/// Returns the zone the instance of `cx` is held in.
fn held_zone<'a>(cx: &Context<'a>) -> Call<&'a str> {
    cx.held
        .and_then(|held| held.fields.get("zone"))
        .and_then(Json::as_str)
        .ok_or_else(|| Failure::Refused(String::from("the instance's zone is not held")))
}

impl Client {
    /// Stages the image of the instance `name`, declared with `fields`, from the stamped image of
    /// `cx`'s host, reporting each part, and returns it, or `None` after reporting why it failed.
    async fn staged(
        &self,
        cx: &mut Context<'_, ()>,
        name: &str,
        fields: &Fields<Json>,
    ) -> Option<Image> {
        let host = cx.host?;
        let Some(raw) = cx.image else {
            cx.note(format!("no stamped image of host `{host}` was given"));
            return None;
        };
        let region = region(fields.get("zone")?.as_str()?)?;
        let mut random = [0u8; 4];
        getrandom::fill(&mut random).ok()?;
        let image = format!("{name}-{}", data_encoding::HEXLOWER.encode(&random));
        cx.note(format!(
            "staging host `{host}`'s image as {image}: packing, uploading through a bucket, and \
             importing"
        ));
        let (staged, left) = self.stage(raw, &image, region).await;
        for left in left {
            cx.leave(left);
        }
        match staged {
            Ok(image) => {
                cx.note(format!(
                    "the image {} is ready; deleted the upload and its bucket",
                    image.0
                ));
                Some(image)
            }
            Err(failure) => {
                cx.note(format!("staging the image: {}", failure.message()));
                None
            }
        }
    }
}

impl Provider for Client {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::Google(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists the project's instances, addresses and firewall rules.
    async fn read(&self, _: &[&Kind]) -> Call<Vec<Listed>> {
        self.list().await
    }

    /// Creates `kind` under the request id of `cx`'s record: an address, labelled with the
    /// cluster's mark, which assigns its IPv4 address; a firewall rule; an instance from the image
    /// `fields` names.
    async fn create(&self, cx: &mut Context<'_>, kind: &Kind, fields: &Fields<Json>) -> Call<Done> {
        let request_id = request_id(cx.offset, &cx.resource.to_string());
        match kind {
            Kind::Address { region, name } => self.create_address(region, name, &request_id).await,
            Kind::Firewall { name } => self
                .create_firewall(name, &request_id)
                .await
                .map(Done::from),
            Kind::Instance { name } => self
                .create_instance(name, &Machine::try_from(fields)?, &request_id)
                .await
                .map(Done::from),
        }
    }

    /// Brings an instance to `fields` under the request id of `cx`'s record. An address and a
    /// firewall rule hold no field to update.
    async fn update(
        &self,
        cx: &mut Context<'_>,
        kind: &Kind,
        _: &str,
        fields: &Fields<Json>,
    ) -> Call<Done> {
        let Kind::Instance { name } = kind else {
            return Err(Failure::Refused(String::from(
                "its kind holds no field to update",
            )));
        };
        let request_id = request_id(cx.offset, &cx.resource.to_string());
        let machine = Machine::try_from(fields)?;
        self.update_instance(held_zone(cx)?, name, &machine, &request_id)
            .await
            .map(Done::from)
    }

    /// Writes the cluster's mark on `kind` under the request id of `cx`'s record: an address's
    /// and an instance's label, and a firewall rule's description.
    async fn mark(&self, cx: &mut Context<'_>, kind: &Kind, _: &str) -> Call<Done> {
        let request_id = request_id(cx.offset, &cx.resource.to_string());
        match kind {
            Kind::Address { region, name } => self
                .label_address(region, name, &request_id)
                .await
                .map(|address| Done::from(address.id.unwrap_or_default().to_string())),
            Kind::Instance { name } => self
                .label_instance(held_zone(cx)?, name, &request_id)
                .await
                .map(Done::from),
            Kind::Firewall { name } => self
                .describe_firewall(name, &request_id)
                .await
                .map(Done::from),
        }
    }

    /// Deletes `kind` under the request id of `cx`'s record: an instance with its disk.
    async fn delete(&self, cx: &mut Context<'_>, kind: &Kind, _: &str) -> Call<Done> {
        let request_id = request_id(cx.offset, &cx.resource.to_string());
        let deleted = match kind {
            Kind::Instance { name } => {
                self.delete_instance(held_zone(cx)?, name, &request_id)
                    .await
            }
            Kind::Address { region, name } => self.delete_address(region, name, &request_id).await,
            Kind::Firewall { name } => self.delete_firewall(name, &request_id).await,
        };
        deleted.map(Done::from)
    }

    /// Makes `kind` anew. An instance's image is staged from its host's stamped image before
    /// either call, so a failed staging deletes nothing, and the image is deleted after them.
    async fn replace(
        &self,
        cx: &mut Context<'_, ()>,
        kind: &Kind,
        id: Option<&str>,
        fields: &Fields<Json>,
    ) -> Made {
        let Kind::Instance { name } = kind else {
            return provider::replace(self, cx, kind, id, fields).await;
        };
        let Some(image) = self.staged(cx, name, fields).await else {
            return Ok(Err(String::from("staging the image failed")));
        };
        let mut staged = fields.clone();
        staged.insert(String::from(IMAGE), Json::from(image.0.clone()));
        let made = provider::replace(self, cx, kind, id, &staged).await;
        match self.delete_image(&image).await {
            Ok(_) => cx.note(format!("deleted the image {}", image.0)),
            Err(failure) => cx.leave(format!("the image {}: {}", image.0, failure.message())),
        }
        made
    }

    /// Deletes every image and bucket of the project that bears the cluster's label.
    async fn sweep(&self) -> Call<Vec<String>> {
        self.sweep_staging().await
    }

    /// Returns the output of an instance's first serial port, in its declared zone.
    async fn serial_output(&self, kind: &Kind, fields: &Fields<Json>) -> Call<String> {
        let Kind::Instance { name } = kind else {
            return Err(Failure::Refused(String::from(
                "only an instance has a serial port",
            )));
        };
        let machine = Machine::try_from(fields)?;
        self.serial_port(Machine::required(machine.zone.as_ref(), "zone")?, name)
            .await
    }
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

/// Fakes of Google's services for tests: an anonymous credential and a recorder of bucket calls.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::{Arc, Mutex};

    use google_cloud_auth::credentials::{Credentials, anonymous};
    use google_cloud_gax::error::Error;
    use google_cloud_gax::error::rpc::{Code, Status};
    use google_cloud_gax::options::RequestOptions;
    use google_cloud_gax::response::Response;
    use google_cloud_storage::client::StorageControl;
    use google_cloud_storage::model::{
        Bucket, CreateBucketRequest, DeleteBucketRequest, DeleteObjectRequest, GetBucketRequest,
        ListBucketsRequest, ListBucketsResponse,
    };
    use google_cloud_storage::stub;

    /// Returns credentials that sign nothing.
    pub(crate) fn anonymous() -> Credentials {
        anonymous::Builder::new().build()
    }

    /// A bucket service that records each call as `<verb> <bucket>` and holds the buckets it
    /// created.
    #[derive(Debug, Default)]
    pub(crate) struct Buckets {
        /// The calls made, in order.
        pub(crate) calls: Mutex<Vec<String>>,
        /// How many reads of a bucket answer not found before it exists.
        pub(crate) hidden: Mutex<u32>,
        /// The buckets that exist, as created.
        pub(crate) held: Mutex<Vec<Bucket>>,
    }

    impl Buckets {
        /// Returns a client over this stub, and the stub.
        pub(crate) fn client(self) -> (StorageControl, Arc<Buckets>) {
            let stub = Arc::new(self);
            (StorageControl::from_stub::<Buckets>(stub.clone()), stub)
        }

        /// Returns the calls made.
        pub(crate) fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("the calls").clone()
        }

        fn record(&self, call: String) {
            self.calls.lock().expect("the calls").push(call);
        }
    }

    fn not_found() -> Error {
        Error::service(
            Status::default()
                .set_code(Code::NotFound)
                .set_message("the bucket does not exist"),
        )
    }

    impl stub::StorageControl for Buckets {
        async fn create_bucket(
            &self,
            req: CreateBucketRequest,
            _: RequestOptions,
        ) -> google_cloud_gax::Result<Response<Bucket>> {
            self.record(format!("create {}", req.bucket_id));
            let bucket = req
                .bucket
                .unwrap_or_default()
                .set_name(format!("projects/_/buckets/{}", req.bucket_id));
            self.held.lock().expect("the buckets").push(bucket.clone());
            Ok(Response::from(bucket))
        }

        async fn get_bucket(
            &self,
            req: GetBucketRequest,
            _: RequestOptions,
        ) -> google_cloud_gax::Result<Response<Bucket>> {
            self.record(format!("get {}", req.name));
            let mut hidden = self.hidden.lock().expect("the count");
            if *hidden > 0 {
                *hidden -= 1;
                return Err(not_found());
            }
            Ok(Response::from(Bucket::new().set_name(req.name)))
        }

        async fn delete_object(
            &self,
            req: DeleteObjectRequest,
            _: RequestOptions,
        ) -> google_cloud_gax::Result<Response<()>> {
            self.record(format!("delete object {}/{}", req.bucket, req.object));
            Ok(Response::from(()))
        }

        async fn delete_bucket(
            &self,
            req: DeleteBucketRequest,
            _: RequestOptions,
        ) -> google_cloud_gax::Result<Response<()>> {
            self.record(format!("delete {}", req.name));
            Ok(Response::from(()))
        }

        async fn list_buckets(
            &self,
            _: ListBucketsRequest,
            _: RequestOptions,
        ) -> google_cloud_gax::Result<Response<ListBucketsResponse>> {
            self.record(String::from("list"));
            let buckets = self.held.lock().expect("the buckets").clone();
            Ok(Response::from(
                ListBucketsResponse::new().set_buckets(buckets),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use google_cloud_gax::error::rpc::Status;
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, method, path, path_regex, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::testing::{Buckets, anonymous};
    use super::*;

    const PROJECT: &str = "/compute/v1/projects/belmont-012";

    fn mark() -> Mark {
        Mark::new(
            "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
                .parse()
                .expect("an id"),
        )
    }

    /// Returns a client of the project against `server`, and the stub of its bucket calls.
    fn client(server: &MockServer, buckets: Buckets) -> (Client, Arc<Buckets>) {
        install_ring();
        let (control, stub) = buckets.client();
        let uri = server.uri();
        let route = Route::loopback(&uri, &uri, control);
        let account = Account {
            project: String::from("belmont-012"),
        };
        (Client::at(&account, anonymous(), mark(), route), stub)
    }

    /// A finished operation whose target is `id`.
    fn done(id: u64) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "kind": "compute#operation", "name": format!("operation-{id}"), "status": "DONE",
            "targetId": id.to_string(),
        }))
    }

    /// An instance of `status` with a boot disk of `size` GB and `machine` as its type.
    fn instance(status: &str, machine: &str, size: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "12", "name": "belmont-012-cloud", "status": status,
            "zone": format!("https://compute.googleapis.com{PROJECT}/zones/us-west1-b"),
            "machineType": format!("{PROJECT}/zones/us-west1-b/machineTypes/{machine}"),
            "disks": [{
                "boot": true, "diskSizeGb": size,
                "source": format!("{PROJECT}/zones/us-west1-b/disks/belmont-012-cloud"),
            }],
        }))
    }

    fn declared(machine: &str, size: u32) -> Machine {
        Machine {
            machine_type: Some(machine.to_owned()),
            zone: Some(String::from("us-west1-b")),
            boot_disk_size: Some(size.to_string()),
            address: None,
            image: None,
        }
    }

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
        assert_eq!(
            request_id::image("a", "insert"),
            request_id::image("a", "insert")
        );
        assert_ne!(
            request_id::image("a", "insert"),
            request_id::image("a", "delete")
        );
    }

    #[test]
    fn a_boot_disk_grows_in_place_and_a_zone_replaces() {
        let instance = Kind::Instance {
            name: String::from("belmont-012-cloud"),
        };
        let info = instance.info();
        assert!(info.replaces("zone") && !info.replaces(ADDRESS));
        assert!(!info.replaces("boot-disk-size"));
        assert!(!info.replaces("machine-type"));
    }

    #[test]
    fn the_retry_set_is_the_transient_statuses() {
        let status = |code: Code| Error::service(Status::default().set_code(code));
        for code in [Code::Unavailable, Code::ResourceExhausted, Code::Internal] {
            assert!(transient(&status(code)), "{code}");
        }
        for code in [
            Code::PermissionDenied,
            Code::InvalidArgument,
            Code::NotFound,
        ] {
            assert!(!transient(&status(code)), "{code}");
        }
        assert!(missing(&status(Code::NotFound)));
        assert!(refused(&status(Code::PermissionDenied)));
        assert!(!refused(&status(Code::Unavailable)));
    }

    // A pack is one `disk.raw` of a whole number of GiB: the disk's bytes, then zeroes.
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

    #[tokio::test]
    async fn an_address_is_reserved_then_labelled_with_the_clusters_mark() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/regions/us-west1/addresses")))
            .and(query_param(
                "requestId",
                "11111111-1111-4111-8111-111111111111",
            ))
            .and(body_partial_json(json!({ "name": "belmont-012-cloud" })))
            .respond_with(done(7))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!(
                "{PROJECT}/regions/us-west1/addresses/belmont-012-cloud"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "7", "name": "belmont-012-cloud", "address": "203.0.113.7",
                "labelFingerprint": "Zm9v",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!(
                "{PROJECT}/regions/us-west1/addresses/belmont-012-cloud/setLabels"
            )))
            .and(body_partial_json(json!({
                "labelFingerprint": "Zm9v",
                "labels": { (Mark::LABEL): mark().label() },
            })))
            .respond_with(done(7))
            .expect(1)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let created = client
            .create_address(
                "us-west1",
                "belmont-012-cloud",
                "11111111-1111-4111-8111-111111111111",
            )
            .await
            .expect("created");
        assert_eq!(created.id, "7");
        assert_eq!(created.assigned[ADDRESS], "203.0.113.7");
    }

    #[tokio::test]
    async fn an_operation_is_polled_until_it_is_done() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "operation-f", "status": "RUNNING",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{PROJECT}/global/operations/operation-f")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "operation-f", "status": "RUNNING",
            })))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{PROJECT}/global/operations/operation-f")))
            .respond_with(done(13))
            .with_priority(2)
            .expect(1..)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let created = client
            .create_firewall("belmont-012-cloud", "11111111-1111-4111-8111-111111111111")
            .await
            .expect("created");
        assert_eq!(created, "13");
    }

    #[tokio::test]
    async fn a_throttled_call_is_made_again() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(2)
            .with_priority(1)
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .respond_with(done(13))
            .with_priority(2)
            .expect(1)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        client
            .create_firewall("belmont-012-cloud", "11111111-1111-4111-8111-111111111111")
            .await
            .expect("created after two 503s");
    }

    #[tokio::test]
    async fn a_refused_call_is_not_made_again() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "error": { "code": 403, "status": "PERMISSION_DENIED", "message": "Required" },
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let failure = client
            .create_firewall("belmont-012-cloud", "11111111-1111-4111-8111-111111111111")
            .await
            .expect_err("refused");
        assert_eq!(
            failure,
            Failure::Refused(String::from("403: PERMISSION_DENIED: Required"))
        );
    }

    /// A finished operation that failed with `code` and `message`.
    fn failed_with(code: &str, message: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "name": "operation-x", "status": "DONE",
            "error": { "errors": [{ "code": code, "message": message }] },
        }))
    }

    #[tokio::test]
    async fn an_operation_that_finishes_with_errors_is_a_refusal() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .respond_with(failed_with("QUOTA_EXCEEDED", "Quota 'FIREWALLS' exceeded"))
            .expect(1)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let failure = client
            .create_firewall("belmont-012-cloud", "11111111-1111-4111-8111-111111111111")
            .await
            .expect_err("refused");
        assert_eq!(
            failure,
            Failure::Refused(String::from("QUOTA_EXCEEDED: Quota 'FIREWALLS' exceeded"))
        );
    }

    #[tokio::test]
    async fn an_operation_that_ends_not_ready_is_begun_again_under_a_derived_request_id() {
        let server = MockServer::start().await;
        let first = "11111111-1111-4111-8111-111111111111";
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .and(query_param("requestId", first))
            .respond_with(failed_with(
                "RESOURCE_NOT_READY",
                "The resource is not ready",
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .and(query_param(
                "requestId",
                request_id::derived(first, "again 1").as_str(),
            ))
            .respond_with(done(13))
            .expect(1)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let created = client
            .create_firewall("belmont-012-cloud", first)
            .await
            .expect("created");
        assert_eq!(created, "13");
    }

    #[tokio::test]
    async fn a_poll_that_fails_leaves_the_outcome_unknown() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "operation-f", "status": "RUNNING",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{PROJECT}/global/operations/operation-f")))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "error": { "code": 403, "status": "PERMISSION_DENIED", "message": "no" },
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let failure = client
            .create_firewall("belmont-012-cloud", "11111111-1111-4111-8111-111111111111")
            .await
            .expect_err("unknown");
        assert!(
            matches!(&failure, Failure::Unknown(text) if text.starts_with("polling the operation: 403")),
            "{failure:?}"
        );
    }

    #[tokio::test]
    async fn deleting_what_is_gone_succeeds() {
        let server = MockServer::start().await;
        for gone in [
            format!("{PROJECT}/regions/us-west1/addresses/a"),
            format!("{PROJECT}/global/firewalls/f"),
            format!("{PROJECT}/global/images/i"),
        ] {
            Mock::given(method("DELETE"))
                .and(path(gone))
                .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                    "error": { "code": 404, "status": "NOT_FOUND", "message": "gone" },
                })))
                .expect(1)
                .mount(&server)
                .await;
        }
        let (client, _) = client(&server, Buckets::default());
        let id = "11111111-1111-4111-8111-111111111111";
        client
            .delete_address("us-west1", "a", id)
            .await
            .expect("an address");
        client.delete_firewall("f", id).await.expect("a rule");
        client
            .delete_image(&Image(String::from("i")))
            .await
            .expect("an image");
    }

    #[tokio::test]
    async fn an_instance_is_created_and_polled_until_it_runs() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/zones/us-west1-b/instances")))
            .and(body_partial_json(json!({
                "name": "belmont-012-cloud",
                "labels": { (Mark::LABEL): mark().label() },
                "tags": { "items": ["belmont-012-cloud"] },
                "disks": [{ "boot": true, "autoDelete": true, "initializeParams": {
                    "diskSizeGb": "30",
                    "sourceImage": "projects/belmont-012/global/images/img",
                } }],
                "networkInterfaces": [{ "accessConfigs": [{ "natIP": "203.0.113.7" }] }],
            })))
            .respond_with(done(12))
            .expect(1)
            .mount(&server)
            .await;
        let instances = format!("{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud");
        Mock::given(method("GET"))
            .and(path(&instances))
            .respond_with(instance("PROVISIONING", "e2-micro", "30"))
            .up_to_n_times(2)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(&instances))
            .respond_with(instance("RUNNING", "e2-micro", "30"))
            .with_priority(2)
            .expect(1..)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let id = client
            .create_instance(
                "belmont-012-cloud",
                &Machine {
                    address: Some(String::from("203.0.113.7")),
                    image: Some(String::from("img")),
                    ..declared("e2-micro", 30)
                },
                "11111111-1111-4111-8111-111111111111",
            )
            .await
            .expect("created");
        assert_eq!(id, "12");
    }

    #[tokio::test]
    async fn a_boot_disk_is_resized_without_stopping_the_instance() {
        let server = MockServer::start().await;
        let instances = format!("{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud");
        Mock::given(method("GET"))
            .and(path(&instances))
            .respond_with(instance("RUNNING", "e2-micro", "10"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!(
                "{PROJECT}/zones/us-west1-b/disks/belmont-012-cloud/resize"
            )))
            .and(body_partial_json(json!({ "sizeGb": "30" })))
            .respond_with(done(5))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("{instances}/stop")))
            .respond_with(done(5))
            .expect(0)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        client
            .update_instance(
                "us-west1-b",
                "belmont-012-cloud",
                &declared("e2-micro", 30),
                "11111111-1111-4111-8111-111111111111",
            )
            .await
            .expect("resized");
    }

    #[tokio::test]
    async fn a_boot_disk_does_not_shrink() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!(
                "{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud"
            )))
            .respond_with(instance("RUNNING", "e2-micro", "30"))
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let failure = client
            .update_instance(
                "us-west1-b",
                "belmont-012-cloud",
                &declared("e2-micro", 10),
                "11111111-1111-4111-8111-111111111111",
            )
            .await
            .expect_err("refused");
        assert!(matches!(failure, Failure::Refused(_)), "{failure:?}");
    }

    #[tokio::test]
    async fn a_new_address_replaces_the_access_configuration_in_place() {
        let server = MockServer::start().await;
        let instances = format!("{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud");
        Mock::given(method("GET"))
            .and(path(&instances))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "12", "name": "belmont-012-cloud", "status": "RUNNING",
                "machineType": format!("{PROJECT}/zones/us-west1-b/machineTypes/e2-micro"),
                "networkInterfaces": [{ "name": "nic0", "accessConfigs": [
                    { "name": "External NAT", "natIP": "203.0.113.7" },
                ] }],
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("{instances}/deleteAccessConfig")))
            .and(query_param("accessConfig", "External NAT"))
            .and(query_param("networkInterface", "nic0"))
            .respond_with(done(12))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("{instances}/addAccessConfig")))
            .and(query_param("networkInterface", "nic0"))
            .and(body_partial_json(
                json!({ "natIP": "203.0.113.9", "type": "ONE_TO_ONE_NAT" }),
            ))
            .respond_with(done(12))
            .expect(1)
            .mount(&server)
            .await;
        for step in ["stop", "start"] {
            Mock::given(method("POST"))
                .and(path(format!("{instances}/{step}")))
                .respond_with(done(12))
                .expect(0)
                .mount(&server)
                .await;
        }
        let (client, _) = client(&server, Buckets::default());
        let machine = Machine {
            address: Some(String::from("203.0.113.9")),
            ..Machine::default()
        };
        client
            .update_instance(
                "us-west1-b",
                "belmont-012-cloud",
                &machine,
                "11111111-1111-4111-8111-111111111111",
            )
            .await
            .expect("readdressed");
        let requests = server.received_requests().await.expect("recorded");
        let order: Vec<&str> = requests
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|request| last(request.url.path()))
            .collect();
        assert_eq!(order, ["deleteAccessConfig", "addAccessConfig"]);
    }

    #[tokio::test]
    async fn a_machine_type_is_set_by_a_stop_and_a_start() {
        let server = MockServer::start().await;
        let instances = format!("{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud");
        Mock::given(method("GET"))
            .and(path(&instances))
            .respond_with(instance("RUNNING", "e2-micro", "30"))
            .mount(&server)
            .await;
        for step in ["stop", "setMachineType", "start"] {
            Mock::given(method("POST"))
                .and(path(format!("{instances}/{step}")))
                .respond_with(done(5))
                .expect(1)
                .mount(&server)
                .await;
        }
        let (client, _) = client(&server, Buckets::default());
        client
            .update_instance(
                "us-west1-b",
                "belmont-012-cloud",
                &declared("e2-small", 30),
                "11111111-1111-4111-8111-111111111111",
            )
            .await
            .expect("retyped");
        let requests = server.received_requests().await.expect("recorded");
        let order: Vec<&str> = requests
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|request| last(request.url.path()))
            .collect();
        assert_eq!(order, ["stop", "setMachineType", "start"]);
    }

    #[tokio::test]
    async fn the_listing_holds_each_kind_with_its_mark() {
        let server = MockServer::start().await;
        let label = mark().label().to_owned();
        Mock::given(method("GET"))
            .and(path(format!("{PROJECT}/aggregated/instances")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": { "zones/us-west1-b": { "instances": [{
                    "id": "12", "name": "belmont-012-cloud", "status": "RUNNING",
                    "zone": "zones/us-west1-b", "machineType": "zones/us-west1-b/machineTypes/e2-micro",
                    "labels": { (Mark::LABEL): label },
                    "disks": [{ "boot": true, "diskSizeGb": "30" }],
                }] } },
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{PROJECT}/aggregated/addresses")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": { "regions/us-west1": { "addresses": [{
                    "id": "11", "name": "belmont-012-cloud", "address": "203.0.113.7",
                    "region": "regions/us-west1", "labels": { (Mark::LABEL): label },
                }] } },
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{PROJECT}/global/firewalls")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "id": "13", "name": "belmont-012-cloud",
                    "description": mark().to_string(),
                    "allowed": [{ "IPProtocol": "all" }], "sourceRanges": ["0.0.0.0/0"],
                }],
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (client, _) = client(&server, Buckets::default());
        let held = client.list().await.expect("listed");
        assert_eq!(held.len(), 3);
        assert!(held.iter().all(|listed| listed.marked));
        let instance = &held[0];
        assert_eq!(instance.id, "12");
        assert_eq!(instance.fields["boot-disk-size"], "30");
        assert_eq!(instance.fields["machine-type"], "e2-micro");
        assert_eq!(held[1].fields[ADDRESS], "203.0.113.7");
        assert_eq!(held[2].fields[INGRESS], INGRESS_ALL);
    }

    // The bucket calls are gRPC, served here by the crate's stub trait; the upload is the JSON
    // API's resumable session, served by the mock.
    #[tokio::test]
    async fn an_image_is_staged_through_a_bucket_awaited_before_the_upload() {
        let server = MockServer::start().await;
        let session = format!("{}/session/1", server.uri());
        Mock::given(method("POST"))
            .and(path_regex("^/upload/storage/v1/b/belmont-[0-9a-f]{32}/o$"))
            .and(query_param("uploadType", "resumable"))
            .respond_with(ResponseTemplate::new(200).insert_header("location", session.as_str()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/session/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": OBJECT, "bucket": "b",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("{PROJECT}/global/images")))
            .and(body_partial_json(json!({
                "labels": { (Mark::LABEL): mark().label() },
                "rawDisk": { "containerType": "TAR" },
                "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }],
            })))
            .respond_with(done(9))
            .expect(1)
            .mount(&server)
            .await;
        let buckets = Buckets::default();
        *buckets.hidden.lock().expect("the count") = 2;
        let (client, stub) = client(&server, buckets);
        let dir = tempfile::tempdir().expect("a directory");
        let raw = dir.path().join("disk.raw");
        fs_err::write(&raw, b"a disk").expect("the disk");
        let (staged, left) = client.stage(&raw, "img", "us-west1").await;
        assert_eq!(staged.expect("staged"), Image(String::from("img")));
        assert!(left.is_empty(), "{left:?}");
        let calls = stub.calls();
        assert!(calls[0].starts_with("create belmont-"), "{calls:?}");
        assert_eq!(
            calls.iter().filter(|call| call.starts_with("get ")).count(),
            3,
            "{calls:?}"
        );
        assert!(calls[4].starts_with("delete object "), "{calls:?}");
        assert!(
            calls[5].starts_with("delete projects/_/buckets/belmont-"),
            "{calls:?}"
        );
        let created = stub.held.lock().expect("the buckets");
        let bucket = &created[0];
        assert_eq!(bucket.location, "US-WEST1");
        assert_eq!(bucket.project, "projects/belmont-012");
        assert_eq!(bucket.labels[Mark::LABEL], mark().label());
        assert!(!dir.path().join("disk.tar.gz").exists());
    }

    #[tokio::test]
    async fn the_sweep_deletes_the_images_and_buckets_that_bear_the_mark() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("{PROJECT}/global/images")))
            .and(query_param(
                "filter",
                format!("labels.{}={}", Mark::LABEL, mark().label()).as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [
                    { "name": "mine", "labels": { (Mark::LABEL): mark().label() } },
                    { "name": "theirs", "labels": { (Mark::LABEL): "other" } },
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{PROJECT}/global/images/mine")))
            .respond_with(done(3))
            .expect(1)
            .mount(&server)
            .await;
        let buckets = Buckets::default();
        buckets.held.lock().expect("the buckets").extend([
            Bucket::new()
                .set_name("projects/_/buckets/belmont-a")
                .set_labels([(Mark::LABEL, mark().label())]),
            Bucket::new()
                .set_name("projects/_/buckets/other")
                .set_labels([(Mark::LABEL, "other")]),
        ]);
        let (client, stub) = client(&server, buckets);
        let swept = client.sweep_staging().await.expect("swept");
        assert_eq!(swept, ["image mine", "bucket belmont-a"]);
        assert!(
            stub.calls()
                .contains(&String::from("delete projects/_/buckets/belmont-a"))
        );
    }
}
