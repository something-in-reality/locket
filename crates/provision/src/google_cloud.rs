//! Google Cloud: a project's Compute Engine instances, one per cloud host of the locket, with
//! the network, address, firewall rule and snapshot schedule each needs, the bucket and service
//! account of its store hosts, and the buckets hosts write to.
//!
//! An account is a project, `accounts/google-cloud/<project>.toml`, which states the project's
//! number and at most its billing account's cost export
//! ([`Project`](declaration::google_cloud::Project)), read by [`cost()`]; the locket's hosts that
//! run in it declare its objects ([`Host`]). The provider's token,
//! `accounts/google-cloud/token.secret`, is a service account's key as JSON, which opens the
//! project's [`Client`] ([`Client::new`]). [`GoogleCloud`] is the provider, and each kind of
//! object a project holds an [`engine::Kind`](crate::engine::Kind) of its own: [`Network`],
//! [`Subnetwork`], [`Address`], [`Firewall`], [`ServiceAccount`], [`Pool`], [`PoolProvider`],
//! [`StoreBucket`], [`HostBucket`], [`Bucket`], [`SnapshotSchedule`], [`Instance`], [`Disk`],
//! [`Image`] and [`Staging`].
//!
//! Every object the locket makes in a project is marked as its own ([`Locket`]): a Compute
//! object's and a service account's `description` is `locket <id>`, the locket's id in iroh's
//! z-base-32 form, and a bucket, which has no description, carries the id as its label
//! `locket-cluster`, a staging bucket its host as `locket-host`. A list reads the locket's
//! objects by that mark and never by a name, and leaves those of the other lockets of its chain,
//! so one project holds a chain's lockets. An object of no mark is declared by nothing and
//! deleted, except a service account, which is left, and what Google made for a service of its
//! own, which is noted; an object of a locket outside the chain fails the list, named.
//!
//! Each object is named after the locket: the network `<locket>`, auto mode, MTU 1500; per host
//! `<locket>-<host>`, an external premium address in the host's region, a firewall rule that
//! admits from anywhere the host's [`Port`](declaration::google_cloud::Port)s, and the instance,
//! on that network and address, tagged by its name, with no metadata. A project a store host runs
//! in ([`Host::store`]) holds the bucket `<project>-<locket>` that backs the store hosts' blob
//! store, deleted objects restorable for 90 days, which `deploy` never removes, and the service
//! account `<locket>-store` the store hosts run as, with Cloud Storage's read-write scope, the
//! bucket's one member. A locket whose names Compute, Cloud Storage or IAM would refuse is
//! refused ([`Locket::refused`], [`Locket::refused_account`]).
//!
//! `deploy`'s service account needs, beside Compute's roles, Storage Admin, Service Account
//! Admin and Service Account User in the project, and IAM's API enabled.
//!
//! A host of the locket, a cloud host or not, may state buckets it writes to in a project
//! ([`Bucket`](declaration::google_cloud::Bucket)): each is `<project>-<locket>-<host>-<name>`,
//! which `deploy` never removes, written with a token the host signs with a key it derives,
//! which the bucket's own provider of the locket's workload identity pool admits
//! ([`federation`]). `deploy`'s service account needs IAM Workload Identity Pool Admin in the
//! project too; a project whose pools it cannot list fails its pool, providers and host buckets
//! alone. The bucket of store hosts and a host's bucket share their settings and the rules of
//! their role's one member.
//!
//! An instance boots the image [`Images`] gives for its host, shared by the locket's instances
//! of one store path: the project keeps it as `<locket>-<digest>`, imported by the first creation
//! that needs it and deleted when the locket imports another of its architecture, or with the
//! locket's network. Its second disk, `<locket>-<host>-volume`, is the host's credential as a FAT
//! volume labelled `locket` ([`Images::volume`]), which the host's system takes at its first boot
//! and removes from the volume. Each image is staged as `disk.raw` in a gzipped tar in the bucket
//! `<project>-<locket>-<host>` of the host's region and imported, the volume's as
//! `<locket>-<host>`; the volume's image, the upload and the bucket are deleted once the instance
//! is made. What an interrupted creation leaves is the host's `staging`, deleted by the plan and
//! by the next creation of the instance first.
//!
//! A host's disk may be snapshotted on a schedule, the resource policy `<locket>-<host>` in its
//! region ([`SnapshotSchedule`]), and a new instance's disk made from a snapshot its host names
//! instead of its image.
//!
//! An instance's machine type and service account are set with it stopped; its disk grows in
//! place, its pool at the next boot, and its schedule is attached and detached in place; a
//! smaller disk, another zone, another architecture or a disk not made from the snapshot its host
//! names needs a new instance. A held instance not running is started. Compute's calls go through its SDK, its
//! operations waited on to their end; Cloud Storage's and IAM's through their JSON APIs over
//! locket's client.
//!
//! ```toml
//! # locket.toml
//! [hosts.forge]
//! system = { project = "acme-infra", zone = "us-central1-a", machine-type = "c4a-standard-4", disk = "100GiB",
//!            snapshots = { every = "4h", keep = "14d" } }
//! ```

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

use google_cloud_auth::credentials::{Credentials, service_account};
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model;
use google_cloud_gax::error::Error as SdkError;
use google_cloud_gax::error::rpc::Code;
use jiff::SignedDuration;
use secrecy::{ExposeSecret as _, SecretString};
use tokio::sync::OnceCell;

use crate::google;
use crate::http::{self, Call, Failure};
use crate::mark;

mod address;
mod bucket;
mod collection;
mod cost;
pub mod federation;
mod firewall;
mod instance;
mod kinds;
mod network;
mod snapshots;
mod staging;

use collection::Collection;
pub use cost::{Cost, cost};
pub use instance::{BootImage, Host, Images};
pub(crate) use kinds::address_key;
pub use kinds::{
    Address, AddressState, Bucket, BucketState, Disk, Firewall, FirewallState, GoogleCloud,
    HostBucket, Image, Instance, InstanceState, Key, Network, NetworkState, Pool, PoolProvider,
    PoolState, ProviderState, ScheduleState, ServiceAccount, SnapshotSchedule, Staging,
    StagingState, StoreBucket, Subnetwork,
};

/// The label of a staging bucket, and of a host's bucket, naming its host, beside the locket's
/// ([`mark::LABEL`]).
const HOST_LABEL: &str = "locket-host";

/// The label of a host's bucket naming the bucket, beside its host's ([`HOST_LABEL`]).
const BUCKET_LABEL: &str = "locket-bucket";

/// The device name of an instance's volume, and the label of the volume's filesystem.
const VOLUME: &str = "locket";

/// The longest name Compute Engine and Cloud Storage take.
const LONGEST: usize = declaration::google_cloud::LONGEST;

/// Compute Engine's API.
const COMPUTE: &str = "https://compute.googleapis.com";

/// Cloud Storage's JSON API.
const STORAGE: &str = "https://storage.googleapis.com/";

/// IAM's API.
const IAM: &str = "https://iam.googleapis.com/";

/// The locket a project's objects belong to: its name, which names them, and its id in iroh's
/// z-base-32 form, which marks them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locket {
    /// The locket's name.
    pub name: String,
    /// The locket's id, in iroh's z-base-32 form: 52 lower-case letters and digits.
    pub id: String,
    /// The ids of the other lockets of its chain, whose objects it leaves.
    pub chain: BTreeSet<String>,
}

impl Locket {
    /// Returns the description that marks an object as the locket's: `locket <id>`.
    fn mark(&self) -> String {
        mark::locket(&self.id)
    }

    /// Returns whether an object of `description` is the locket's.
    fn owns(&self, description: Option<&str>) -> bool {
        description.and_then(mark::id) == Some(self.id.as_str())
    }

    /// Returns whether a bucket of `labels` is the locket's.
    fn labels(&self, labels: &BTreeMap<String, String>) -> bool {
        labels.get(mark::LABEL) == Some(&self.id)
    }

    /// Returns the name of `host`'s address, firewall rule, instance, boot disk and volume's
    /// image: `<locket>-<host>`.
    fn named(&self, host: &str) -> String {
        format!("{}-{host}", self.name)
    }

    /// Returns the name of `host`'s volume's disk: `<locket>-<host>-volume`.
    fn volume(&self, host: &str) -> String {
        format!("{}-{host}-volume", self.name)
    }

    /// Returns the name the locket keeps the image of store path digest `digest` under:
    /// `<locket>-<digest>`.
    fn kept(&self, digest: &str) -> String {
        format!("{}-{digest}", self.name)
    }

    /// Returns the bucket the instance of `host` in `project` is staged in:
    /// `<project>-<locket>-<host>`.
    fn bucket(&self, project: &str, host: &str) -> String {
        format!("{project}-{}-{host}", self.name)
    }

    /// Returns the name of `host`'s bucket `name` in `project`:
    /// `<project>-<locket>-<host>-<name>`.
    fn stored(&self, project: &str, host: &str, name: &str) -> String {
        format!("{}-{name}", self.bucket(project, host))
    }

    /// Returns the id of the locket's workload identity pool in a project: `locket-<name>`.
    #[must_use]
    pub fn pool(&self) -> String {
        format!("locket-{}", self.name)
    }

    /// Returns the host an object of the locket named `name` is of: `name` without
    /// `<locket>-`.
    fn host<'a>(&self, name: &'a str) -> Option<&'a str> {
        name.strip_prefix(self.name.as_str())?.strip_prefix('-')
    }

    /// Returns why Compute or Cloud Storage would refuse the names of `host`'s objects in
    /// `project`: a locket's name that starts with no lower-case letter, as a Compute name
    /// must; a host named `<other>-volume`, whose boot disk takes the name of the volume's disk of
    /// a host `<other>`; a name of a disk, a kept image or a staging bucket longer than 63
    /// characters.
    #[must_use]
    pub fn refused(&self, project: &str, host: &str) -> Option<String> {
        let locket = &self.name;
        if !locket.starts_with(|c: char| c.is_ascii_lowercase()) {
            return Some(format!(
                "invalid locket `{locket}` of cloud host `{host}`: Compute Engine names its \
                 objects `{locket}-…`, and a name starts with a lower-case letter"
            ));
        }
        if let Some(other) = host.strip_suffix("-volume") {
            return Some(format!(
                "invalid cloud host `{host}` of locket `{locket}`: its boot disk `{}` is the \
                 name of the volume's disk of a host `{other}`",
                self.named(host)
            ));
        }
        let digest = "0".repeat(32);
        let names = [
            ("volume's disk", self.volume(host)),
            ("kept image", self.kept(&digest)),
            ("staging bucket", self.bucket(project, host)),
        ];
        let (what, name) = names.into_iter().find(|(_, name)| name.len() > LONGEST)?;
        Some(format!(
            "invalid cloud host `{host}` of locket `{locket}` in project `{project}`: its \
             {what} `{name}` is longer than {LONGEST} characters"
        ))
    }
}

/// Returns the last segment of `link`, a Compute URL or a bare name.
fn last(link: &str) -> &str {
    link.rsplit('/').next().unwrap_or(link)
}

/// Returns the region of `zone`, a zone's name.
fn region(zone: &str) -> &str {
    zone.rsplit_once('-').map_or(zone, |(region, _)| region)
}

/// Returns the failure an SDK error stands for: an answer's status as [`Failure::answered`]
/// reads it, with Compute's message; an operation's error by its code; and any other error, of a
/// request that was not answered, unknown.
fn failure(error: &SdkError) -> Failure {
    let message = error
        .status()
        .map(|status| status.message.clone())
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| error.to_string());
    match (error.http_status_code(), error.status()) {
        (Some(status), _) => Failure::answered(status, format!("{status}: {message}")),
        (None, Some(status)) => match status.code {
            Code::NotFound => Failure::Absent(message),
            Code::Unavailable | Code::Internal | Code::DeadlineExceeded | Code::Unknown => {
                Failure::Unknown(message)
            }
            _ => Failure::Refused(message),
        },
        (None, None) if error.is_authentication() => Failure::Refused(message),
        (None, None) => Failure::Unknown(message),
    }
}

/// Returns the failure `operation` ended with, when it did: Compute ends an operation `DONE` with
/// its errors in the operation itself, each `<code>: <message>`, under the HTTP status the
/// request would have answered, as [`Failure::answered`] reads it.
fn ended(operation: &model::Operation) -> Option<Failure> {
    let errors = operation.error.iter().flat_map(|error| &error.errors);
    let mut messages: Vec<String> = errors
        .map(|error| {
            let code = error.code.as_deref().unwrap_or("UNKNOWN");
            format!("{code}: {}", error.message.as_deref().unwrap_or_default())
        })
        .collect();
    if messages.is_empty() {
        messages.extend(operation.http_error_message.clone());
    }
    let status = operation.http_error_status_code;
    if messages.is_empty() && status.is_none_or(|status| status < 400) {
        return None;
    }
    let message = messages.join("; ");
    Some(match status.and_then(|status| u16::try_from(status).ok()) {
        Some(status) => Failure::answered(status, format!("{status}: {message}")),
        None => Failure::Refused(message),
    })
}

/// Returns the credentials of the service account key `key`.
///
/// # Errors
///
/// [`Failure::Refused`] when `key` is not a service account's key as JSON.
fn credentials(key: &SecretString) -> Call<Credentials> {
    let key = google::service_account(key.expose_secret())?;
    service_account::Builder::new(key)
        .build()
        .map_err(|error| google::refused(&identity::Report::new(&error).to_string()))
}

/// Returns the SDK call's outcome as a [`Call`].
fn called<T>(outcome: Result<T, SdkError>) -> Call<T> {
    outcome.map_err(|error| failure(&error))
}

/// The SDK's clients of the calls locket makes.
#[derive(Debug)]
struct Sdk {
    networks: client::Networks,
    addresses: client::Addresses,
    firewalls: client::Firewalls,
    instances: client::Instances,
    disks: client::Disks,
    resource_policies: client::ResourcePolicies,
    snapshots: client::Snapshots,
    images: client::Images,
    subnetworks: client::Subnetworks,
    machine_types: client::MachineTypes,
}

/// What one observe read of a project that several kinds' lists share, each read once.
#[derive(Default)]
struct Read {
    images: OnceCell<Vec<model::Image>>,
    disks: OnceCell<Vec<(String, model::Disk)>>,
    buckets: OnceCell<Vec<bucket::Bucket>>,
    pool: OnceCell<Option<federation::Held>>,
}

/// The buckets hosts state in a project, by host and name, with how often each host writes a
/// snapshot to its bucket.
pub type Stated = BTreeMap<(String, String), SignedDuration>;

/// One project's client, of one locket: the project's name, the locket, the service account's
/// credentials, Compute's, Cloud Storage's and IAM's endpoints, the SDK's clients once built,
/// locket's HTTP client, the source of its hosts' disks, when given, what the current observe
/// read, the project's number its file states, and the buckets hosts state in it.
pub struct Client<'a> {
    project: String,
    locket: Locket,
    credentials: Credentials,
    compute: String,
    storage: String,
    iam: String,
    sdk: OnceCell<Sdk>,
    http: reqwest::Client,
    images: Option<&'a dyn Images>,
    read: RefCell<Rc<Read>>,
    number: Option<u64>,
    stated: Stated,
}

impl fmt::Debug for Client<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("google_cloud::Client")
            .field("project", &self.project)
            .field("locket", &self.locket.name)
            .finish_non_exhaustive()
    }
}

/// Builds the SDK's client of `builder`, with `credentials`, against `endpoint`.
macro_rules! built {
    ($client:ty, $credentials:expr, $endpoint:expr) => {
        <$client>::builder()
            .with_credentials($credentials.clone())
            .with_endpoint($endpoint)
            .build()
            .await
            .map_err(|error| {
                Failure::Refused(format!("failed to build Compute's client: {error}"))
            })?
    };
}

impl<'a> Client<'a> {
    /// Returns the client of `locket`'s objects in `project`, authenticated by the service
    /// account key `key`, whose hosts' disks `images` gives, when given.
    ///
    /// # Errors
    ///
    /// [`Failure::Refused`] when `key` is not a service account's key as JSON.
    pub fn new(
        project: &str,
        locket: Locket,
        key: &SecretString,
        images: Option<&'a dyn Images>,
    ) -> Call<Client<'a>> {
        Ok(Client::at(
            project,
            locket,
            credentials(key)?,
            (COMPUTE, STORAGE, IAM),
            images,
        ))
    }

    /// Returns the client, whose project's file states `number`, and in whose project hosts
    /// state the buckets `stated`, each checked for its newest snapshot against its interval.
    #[must_use]
    pub fn with_buckets(self, number: u64, stated: Stated) -> Client<'a> {
        Client {
            number: Some(number),
            stated,
            ..self
        }
    }

    /// Returns the client of `locket`'s objects in `project` with `credentials`, against Compute
    /// at `compute`, Cloud Storage at `storage` and IAM at `iam`, whose hosts' disks `images`
    /// gives, when given. The SDK's HTTP client takes rustls's default provider, which this
    /// installs as ring.
    pub(crate) fn at(
        project: &str,
        locket: Locket,
        credentials: Credentials,
        (compute, storage, iam): (&str, &str, &str),
        images: Option<&'a dyn Images>,
    ) -> Client<'a> {
        http::install_ring();
        Client {
            project: project.to_owned(),
            locket,
            credentials,
            compute: compute.to_owned(),
            storage: storage.to_owned(),
            iam: iam.to_owned(),
            sdk: OnceCell::new(),
            http: http::client(),
            images,
            read: RefCell::default(),
            number: None,
            stated: Stated::new(),
        }
    }

    /// Drops what the current observe read: the next list reads the project again.
    fn reread(&self) {
        *self.read.borrow_mut() = Rc::default();
    }

    /// Returns what the current observe read.
    fn read(&self) -> Rc<Read> {
        Rc::clone(&self.read.borrow())
    }

    /// Returns the SDK's clients, built on first use.
    async fn sdk(&self) -> Call<&Sdk> {
        self.sdk
            .get_or_try_init(|| async {
                let (credentials, endpoint) = (&self.credentials, &self.compute);
                Ok::<_, Failure>(Sdk {
                    networks: built!(client::Networks, credentials, endpoint),
                    addresses: built!(client::Addresses, credentials, endpoint),
                    firewalls: built!(client::Firewalls, credentials, endpoint),
                    instances: built!(client::Instances, credentials, endpoint),
                    disks: built!(client::Disks, credentials, endpoint),
                    resource_policies: built!(client::ResourcePolicies, credentials, endpoint),
                    snapshots: built!(client::Snapshots, credentials, endpoint),
                    images: built!(client::Images, credentials, endpoint),
                    subnetworks: built!(client::Subnetworks, credentials, endpoint),
                    machine_types: built!(client::MachineTypes, credentials, endpoint),
                })
            })
            .await
    }

    /// Waits for `operation`'s poller to its end, and fails with the error the operation ended
    /// with ([`ended`]).
    async fn done<P>(&self, poller: P) -> Call<()>
    where
        P: google_cloud_lro::Poller<model::Operation, model::Operation>,
    {
        let operation = called(poller.until_done().await)?;
        ended(&operation).map_or(Ok(()), Err)
    }
}
