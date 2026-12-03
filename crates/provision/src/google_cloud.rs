//! `google_cloud`: a Compute Engine project's machines, one instance per cloud host of the
//! locket, with the network, address and firewall rule each needs.
//!
//! An account is a project, `accounts/google-cloud/<project>.toml`, which states the project's
//! number, `number = <number>`, and declares nothing else of its own: every NixOS host's
//! configuration carries the number, which the audience of a bucket's tokens and the principal a
//! bucket grants name. Its resources derive from the locket's hosts that name it ([`Host`],
//! given by [`Declared::with_hosts`](crate::Declared::with_hosts)); without them, as when the
//! locket fails to read, a project is not read. The provider's token,
//! `accounts/google-cloud/token.secret`, is a service account's key as JSON.
//!
//! Every object locket makes in a project belongs to one locket ([`Locket`]): its
//! `description` is `locket <id>`, the locket's id in iroh's z-base-32 form, and a staging
//! bucket, which has no description, carries the id as its label `locket-cluster` and its host as
//! `locket-host`. A read lists this locket's objects as their kinds, decided by that mark and
//! never by a name, and leaves those of the other lockets of its chain, so one project holds a
//! chain's lockets. Everything else in the project of the kinds locket manages is declared by
//! nothing and removed: an object of no mark is listed as [`Kind::Undeclared`], and one of a
//! locket outside the chain fails the read, named ([`undeclared`] states the rules and what Google
//! made for itself, which is left). Each is named after the locket: the network
//! `<locket>`, with a subnet in each region, MTU 1500; and per host `<locket>-<host>`: an
//! external premium address in the host's region, a firewall rule that admits from anywhere the
//! host's [`Port`]s, those its system's firewall admits, and the instance, on that network and
//! address, tagged by its name, with no
//! service account and no metadata. A locket whose names Compute or Cloud Storage would refuse
//! is refused when its hosts are given ([`Locket::refused`]).
//!
//! A host of the locket, a cloud host or not, may state buckets it writes to in a project
//! ([`Bucket`], given by [`Declared::with_requirements`](crate::Declared::with_requirements)):
//! each is a bucket of its own, which `deploy` never removes ([`buckets`] states the rules),
//! written with a token the host signs with a key it derives, which the bucket's own provider of
//! the locket's workload identity pool admits ([`federation`]). `deploy`'s service account then
//! needs, beside Compute's roles, Storage Admin and IAM Workload Identity Pool Admin in the
//! project, and IAM's API enabled; every read lists the project's pools.
//!
//! An instance boots the image [`Images`] gives for its host, the base image of its platform for
//! every host but the bootstrap's, which carries no credential and is shared by the locket's
//! instances: the project keeps it as `<locket>-<digest>`, the digest of its store path, imported
//! by the first creation that needs it and deleted when the locket imports another of its
//! architecture, or with the locket's network. Its second disk, `<locket>-<host>-volume`, is the
//! host's credential as a FAT volume labelled `locket` ([`Images::volume`]), which the host's
//! system takes at its first boot and removes from the volume; the wiped disk stays attached and
//! is deleted with the instance. Each image is staged as `disk.raw` in a gzipped tar in the bucket
//! `<project>-<locket>-<host>` of the host's region and imported, the volume's as
//! `<locket>-<host>`; the volume's image, the upload and the bucket are deleted once the instance
//! is made. An interrupted creation leaves them, listed as the host's `staging`, which `deploy`
//! removes, as the next creation of the instance does first.
//!
//! An instance's machine type is set by stopping it, and its disk grows in place, its pool at the
//! next boot; a smaller disk, another zone or another architecture needs a new instance. A held
//! instance not running is started. Compute's own calls go through its SDK, its operations waited
//! on to their end; the staging bucket through Cloud Storage's JSON API over locket's client.
//!
//! An undeclared object shows in `diff` as `- google-cloud/<project>/undeclared <kind>
//! <location>/<name>`, and `deploy` deletes the undeclared in the reverse of the steps' order.
//!
//! ```toml
//! # locket.toml
//! [hosts.forge]
//! system = { project = "acme-infra", zone = "us-central1-a", machine-type = "c4a-standard-4", disk = "100GiB" }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use google_cloud_auth::credentials::{Credentials, service_account};
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model;
use google_cloud_gax::error::Error as SdkError;
use google_cloud_gax::error::rpc::Code;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use tokio::sync::OnceCell;

use crate::Error;
use crate::google;
use crate::http::{self, Call, Failure};
use crate::kind::{self, Info};
use crate::mark;
use crate::plan::{Difference, Fields, Listed, Listing};
use crate::provider::Provider;
use crate::resource::Kind as ResourceKind;

mod address;
mod buckets;
pub mod federation;
mod firewall;
mod instance;
mod network;
mod staging;
mod undeclared;

use address::{ADDRESS_TYPE, NETWORK_TIER};
pub use buckets::Bucket;
use buckets::LOCATION;
pub(crate) use buckets::{Stated, resources as bucket_resources};
use firewall::{ALLOWED, SOURCE_RANGES, TARGET_TAGS, allowed};
pub use firewall::{Port, Protocol};
use instance::{ARCHITECTURE, DISK, MACHINE_TYPE, RUNNING, STARTING, STATUS, ZONE};
pub use instance::{Architecture, BootImage, Host, Images};
use network::{AUTO_SUBNETS, MTU};
pub use undeclared::Collection;
use undeclared::{Found, Object};

#[cfg(test)]
mod tests;

/// The label of a staging bucket naming the host it stages, beside the locket's
/// ([`mark::LABEL`]).
const HOST_LABEL: &str = "locket-host";

/// The device name of an instance's volume, and the label of the volume's filesystem.
const VOLUME: &str = "locket";

/// The longest name Compute Engine and Cloud Storage take.
const LONGEST: usize = 63;

/// Compute Engine's API.
const COMPUTE: &str = "https://compute.googleapis.com";

/// Cloud Storage's JSON API.
const STORAGE: &str = "https://storage.googleapis.com/";

/// IAM's API.
const IAM: &str = "https://iam.googleapis.com/";

/// A Google Cloud resource of a project, of the locket, by the host it is of.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// The locket's network.
    Network,
    /// The external address of `host` in `region`.
    Address {
        /// The address's region.
        region: String,
        /// The host it is of.
        host: String,
    },
    /// The firewall rule of `host`.
    Firewall {
        /// The host it is of.
        host: String,
    },
    /// The locket's workload identity pool.
    Pool,
    /// The identity provider of `host`'s bucket `name`.
    Provider {
        /// The host whose tokens it admits.
        host: String,
        /// The bucket's name.
        name: String,
    },
    /// `host`'s bucket `name`.
    Bucket {
        /// The host that writes to it.
        host: String,
        /// Its name, as the host states it.
        name: String,
    },
    /// The instance of `host`.
    Instance {
        /// The host it is of.
        host: String,
    },
    /// The volume's image, with its upload and bucket, left by an interrupted creation of the
    /// instance of `host`.
    Staging {
        /// The host it is of.
        host: String,
    },
    /// An object of `collection` locket did not create, which nothing declares.
    Undeclared {
        /// Its kind.
        collection: Collection,
        /// Its region or zone; `None` for a global object.
        location: Option<String>,
        /// Its name.
        name: String,
    },
}

impl Kind {
    /// Returns the cloud host whose instance this is.
    #[must_use]
    pub fn host(&self) -> Option<&str> {
        match self {
            Kind::Instance { host } => Some(host),
            _ => None,
        }
    }
}

impl kind::Kind for Kind {
    fn info(&self) -> &'static Info {
        match self {
            Kind::Network => &network::INFO,
            Kind::Address { .. } => &address::INFO,
            Kind::Firewall { .. } => &firewall::INFO,
            Kind::Pool => &federation::POOL,
            Kind::Provider { .. } => &federation::PROVIDER,
            Kind::Bucket { .. } => &buckets::BUCKET,
            Kind::Instance { .. } => &instance::INFO,
            Kind::Staging { .. } => &staging::INFO,
            Kind::Undeclared { collection, .. } => undeclared::info(*collection),
        }
    }

    /// Returns whether `held` agrees with `declared`: a declared running instance by any status
    /// of [`STARTING`], a bucket's location by any, as its creation alone reads it, and any
    /// other value by equality.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (self, field) {
            (Kind::Instance { .. }, STATUS) => held
                .and_then(Json::as_str)
                .is_some_and(|status| STARTING.contains(&status)),
            (Kind::Bucket { .. }, LOCATION) => true,
            _ => held == Some(declared),
        }
    }

    /// Returns whether `difference` needs a new object: a field only a new object takes, or an
    /// instance's disk smaller than held, which Compute does not shrink.
    fn replaces(&self, difference: &Difference) -> bool {
        let smaller = || match (difference.declared.as_u64(), difference.held.as_u64()) {
            (Some(declared), Some(held)) => declared < held,
            _ => false,
        };
        self.info().replaces(&difference.field)
            || matches!(self, Kind::Instance { .. }) && difference.field == DISK && smaller()
    }
}

impl fmt::Display for Kind {
    /// Writes `network`, `address/<region>/<host>`, `firewall/<host>`, `pool`,
    /// `provider/<host>/<name>`, `bucket/<host>/<name>`, `instance/<host>` or
    /// `staging/<host>`, and an undeclared object as `undeclared <kind> <location>/<name>`, its
    /// location where it has one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Network => write!(f, "network"),
            Kind::Address { region, host } => write!(f, "address/{region}/{host}"),
            Kind::Firewall { host } => write!(f, "firewall/{host}"),
            Kind::Pool => write!(f, "pool"),
            Kind::Provider { host, name } => write!(f, "provider/{host}/{name}"),
            Kind::Bucket { host, name } => write!(f, "bucket/{host}/{name}"),
            Kind::Instance { host } => write!(f, "instance/{host}"),
            Kind::Staging { host } => write!(f, "staging/{host}"),
            Kind::Undeclared {
                collection,
                location,
                name,
            } => match location {
                Some(location) => write!(f, "undeclared {collection} {location}/{name}"),
                None => write!(f, "undeclared {collection} {name}"),
            },
        }
    }
}

/// A project: `<project>.toml`, which states the project's number, with the locket and its
/// hosts in the project once [`Declared::with_hosts`](crate::Declared::with_hosts) gave them,
/// and each bucket hosts state in it once
/// [`Declared::with_requirements`](crate::Declared::with_requirements) gave them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Project {
    /// The project's number, which Google names it by beside its id: the audience of a host's
    /// tokens and the principal a bucket grants its role name it.
    pub(crate) number: u64,
    /// The locket and its hosts in the project; `None` before they are given.
    #[serde(skip)]
    pub(crate) locket: Option<(Locket, Vec<Host>)>,
    /// Each bucket hosts state in the project.
    #[serde(skip)]
    pub(crate) buckets: Stated,
}

/// Returns the number `text`, the file `accounts/google-cloud/<project>.toml`, states.
///
/// # Errors
///
/// [`Error::Toml`](crate::Error::Toml) when the file breaks its grammar.
pub fn number(project: &str, text: &str) -> crate::Result<u64> {
    let path = format!("{}/google-cloud/{project}.toml", crate::ACCOUNTS);
    Ok(crate::declared::parse::<Project>(&path, text)?.number)
}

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

/// A zone of Compute Engine, `<region>-<letter>`, as `us-central1-a`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Zone(String);

impl Zone {
    /// Returns the zone's region: the zone without its letter.
    #[must_use]
    pub(crate) fn region(&self) -> &str {
        region(&self.0)
    }
}

impl FromStr for Zone {
    type Err = Error;

    /// Reads `<region>-<letter>`: a region of lower-case words joined by `-`, ending in a digit,
    /// and one lower-case letter.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] for any other text.
    fn from_str(text: &str) -> Result<Zone, Error> {
        let refused = || {
            Error::declared(format!(
                "invalid zone `{text}`: expected `<region>-<letter>`, as `us-central1-a`"
            ))
        };
        let (region, letter) = text.rsplit_once('-').ok_or_else(refused)?;
        let lower = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        };
        let letter = letter.len() == 1 && letter.chars().all(|c| c.is_ascii_lowercase());
        let region = region.contains('-')
            && region.split('-').all(lower)
            && region.ends_with(|c: char| c.is_ascii_digit());
        if letter && region {
            Ok(Zone(text.to_owned()))
        } else {
            Err(refused())
        }
    }
}

impl TryFrom<String> for Zone {
    type Error = Error;

    fn try_from(text: String) -> Result<Zone, Error> {
        text.parse()
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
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

/// Returns the resources `hosts`, of `locket`, declare in `project`, with their fields: the
/// locket's network, when one names it, and each host's address, firewall rule and instance.
///
/// # Errors
///
/// [`Error::Declared`] when a host's names are refused
/// ([`Locket::refused`]).
pub(crate) fn resources(
    locket: &Locket,
    project: &str,
    hosts: &[Host],
) -> crate::Result<Vec<(Kind, Fields<Json>)>> {
    let fields = |value: Json| -> Fields<Json> {
        serde_json::from_value(value).expect("an object's fields")
    };
    let mut resources = Vec::new();
    for host in hosts {
        if let Some(refused) = locket.refused(project, &host.name) {
            return Err(Error::declared(refused));
        }
        let name = locket.named(&host.name);
        resources.push((
            host.address(),
            fields(json!({ ADDRESS_TYPE: "EXTERNAL", NETWORK_TIER: "PREMIUM" })),
        ));
        resources.push((
            Kind::Firewall {
                host: host.name.clone(),
            },
            fields(json!({
                ALLOWED: allowed(&host.ports),
                SOURCE_RANGES: ["0.0.0.0/0"],
                TARGET_TAGS: [name],
            })),
        ));
        resources.push((
            Kind::Instance {
                host: host.name.clone(),
            },
            fields(json!({
                ZONE: host.zone.to_string(),
                MACHINE_TYPE: host.machine_type,
                DISK: host.disk,
                ARCHITECTURE: host.architecture.to_string(),
                STATUS: RUNNING,
            })),
        ));
    }
    if !resources.is_empty() {
        resources.push((
            Kind::Network,
            fields(json!({ AUTO_SUBNETS: true, MTU: 1500 })),
        ));
    }
    Ok(resources)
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
    images: client::Images,
    subnetworks: client::Subnetworks,
    machine_types: client::MachineTypes,
}

/// One project's client, of one locket: the project's name, the locket, the service account's
/// credentials, Compute's, Cloud Storage's and IAM's endpoints, the SDK's clients once built,
/// locket's HTTP client, the source of its hosts' disks, when given, each bucket hosts state in
/// the project, and the project's number its account file states, when any is stated.
pub(crate) struct Client<'a> {
    project: String,
    locket: Locket,
    credentials: Credentials,
    compute: String,
    storage: String,
    iam: String,
    sdk: OnceCell<Sdk>,
    http: reqwest::Client,
    images: Option<&'a dyn Images>,
    buckets: Stated,
    number: Option<u64>,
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
    /// [`google::refused`] when `key` is not a service account's key as JSON.
    pub(crate) fn new(
        project: &str,
        locket: Locket,
        key: &str,
        images: Option<&'a dyn Images>,
    ) -> Call<Client<'a>> {
        let key = google::service_account(crate::Provider::GoogleCloud, key)?;
        let credentials = service_account::Builder::new(key)
            .build()
            .map_err(|error| {
                let why = crate::pass::refused(&error);
                google::refused(crate::Provider::GoogleCloud, why.message())
            })?;
        Ok(Client::at(
            project,
            locket,
            credentials,
            (COMPUTE, STORAGE, IAM),
            images,
        ))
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
            buckets: Stated::new(),
            number: None,
        }
    }

    /// Returns the client, which checks each bucket of `buckets` for its newest snapshot
    /// against its interval, and the project's number against `number`, its account file's.
    #[must_use]
    pub(crate) fn with_buckets(self, buckets: Stated, number: u64) -> Client<'a> {
        Client {
            buckets,
            number: Some(number),
            ..self
        }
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

impl Client<'_> {
    /// Returns the host the object `name` of `description` is of, when the locket's mark says
    /// it is the locket's.
    fn owned(&self, name: Option<&str>, description: Option<&str>) -> Option<String> {
        if !self.locket.owns(description) {
            return None;
        }
        self.locket.host(name?).map(str::to_owned)
    }
}

impl Provider for Client<'_> {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::GoogleCloud(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists the locket's network, addresses, firewall rules and instances, what its
    /// interrupted creations staged, its pool and its providers, and each bucket of a host
    /// `scope` declares, noting each other one; nothing of another locket's or of none. Of each instance of
    /// `scope` the project does not hold whose image the locket does not keep, imports the
    /// instance when this machine gives the image, and fails it when the image fails to evaluate
    /// or this machine cannot give it ([`BootImage::unavailable`]), so nothing is made for it.
    async fn read(&self, scope: &[&Kind]) -> Call<Listing> {
        let (
            networks,
            addresses,
            firewalls,
            instances,
            disks,
            held_images,
            buckets,
            (pool, providers),
        ) = futures_util::try_join!(
            self.networks(),
            self.addresses(),
            self.firewalls(),
            self.instances(),
            self.disks(),
            self.project_images(),
            self.project_buckets(),
            self.pool(),
        )?;
        let number = pool.as_ref().and_then(|pool| pool.number);
        let (stored, kept, refused) = self.stored_buckets(&buckets, scope, number).await?;
        let (images, others): (Vec<_>, Vec<_>) = held_images
            .into_iter()
            .partition(|image| self.locket.owns(image.description.as_deref()));
        let mut found = Found::default();
        for image in &others {
            let object = Object::new(
                Collection::Image,
                None,
                image.name.as_deref(),
                image.description.as_deref(),
                &image.labels,
            );
            self.sort(object, &mut found);
        }
        let staging = self.staging_buckets(buckets.iter().cloned());
        let staged = self.staged(&images, staging);
        let found = (networks
            .and(addresses)
            .and(firewalls)
            .and(instances)
            .and(disks))
        .and(found)
        .and(self.undeclared_buckets(&buckets));
        if !found.foreign.is_empty() {
            let named: Vec<String> = (found.foreign.iter())
                .map(|(kind, id)| format!("`{kind}` of locket `{id}`"))
                .collect();
            return Err(Failure::Refused(format!(
                "project `{}` holds objects of lockets outside this chain: {}",
                self.project,
                named.join(", ")
            )));
        }
        let mut failed = refused;
        let mut imports = BTreeSet::new();
        if let Some(source) = self.images {
            let held = |kind: &Kind| {
                let kind = ResourceKind::GoogleCloud(kind.clone());
                found.listed.iter().any(|listed| listed.kind == kind)
            };
            let kept = |name: &str| {
                images
                    .iter()
                    .any(|image| image.name.as_deref() == Some(name))
            };
            for kind in scope.iter().filter(|kind| !held(kind)) {
                let Some(host) = kind.host() else {
                    continue;
                };
                let kind = ResourceKind::GoogleCloud((*kind).clone());
                let image = match source.image(host).await {
                    Ok(image) => image,
                    Err(failure) => {
                        failed.push((kind, failure));
                        continue;
                    }
                };
                let name = self.locket.kept(&image.digest);
                match image.unavailable {
                    _ if kept(&name) => {}
                    None => {
                        imports.insert(kind);
                    }
                    Some(why) => {
                        let refused = format!(
                            "cannot give the image of host `{host}`: project `{}` keeps no \
                             `{name}` of locket `{}`, and {why}",
                            self.project, self.locket.name
                        );
                        failed.push((kind, Failure::Refused(refused)));
                    }
                }
            }
        }
        let listed = (found.listed.into_iter())
            .chain(pool.map(|pool| pool.listed))
            .chain(providers)
            .chain(stored)
            .chain(staged)
            .collect::<Vec<_>>();
        let mut notes = found.notes;
        notes.extend(kept);
        Ok(Listing {
            failed,
            imports,
            notes,
            ..Listing::from(listed)
        })
    }

    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        match kind {
            Kind::Network => self.create_network().await,
            Kind::Address { region, host } => self.create_address(region, host).await,
            Kind::Firewall { host } => self.create_firewall(host, fields).await,
            Kind::Pool => self.create_pool().await,
            Kind::Provider { host, name } => self.create_provider(host, name, fields).await,
            Kind::Bucket { host, name } => self.create_bucket(host, name, fields).await,
            Kind::Instance { host } => self.create_instance(host, fields).await,
            Kind::Staging { .. } | Kind::Undeclared { .. } => {
                unreachable!("`{kind}` is listed and never declared: the plan creates none")
            }
        }
    }

    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        match kind {
            Kind::Firewall { .. } => self.update_firewall(&held.id, fields).await,
            Kind::Instance { .. } => self.update_instance(held, fields).await,
            Kind::Bucket { .. } => self.update_bucket(kind, held, fields).await,
            Kind::Pool => self.update_pool(fields).await,
            Kind::Provider { host, name } => self.update_provider(host, name, fields).await,
            Kind::Network | Kind::Address { .. } => {
                unreachable!("every field of `{kind}` only a new one takes (`Info::replaced_by`)")
            }
            Kind::Staging { .. } | Kind::Undeclared { .. } => {
                unreachable!("`{kind}` is listed and never declared: the plan updates none")
            }
        }
    }

    /// Deletes `kind` as [`Client::remove`] deletes an object of its collection, and with the
    /// network the images the locket keeps.
    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        let scoped = || {
            id.split_once('/')
                .ok_or_else(|| Failure::Refused(format!("`{kind}` held as `{id}` has no scope")))
        };
        match kind {
            Kind::Network => {
                self.remove(Collection::Network, None, id).await?;
                self.delete_cached().await
            }
            Kind::Address { .. } => {
                let (region, name) = scoped()?;
                self.remove(Collection::Address, Some(region), name).await
            }
            Kind::Firewall { .. } => self.remove(Collection::Firewall, None, id).await,
            Kind::Bucket { .. } => {
                unreachable!("a read lists a host's bucket only while a host declares it")
            }
            Kind::Pool | Kind::Provider { .. } => {
                unreachable!("`{kind}` is archived, disabled, and never deleted")
            }
            Kind::Instance { .. } => {
                let (zone, name) = scoped()?;
                self.remove(Collection::Instance, Some(zone), name).await
            }
            Kind::Staging { host } => self.unstage(host).await,
            Kind::Undeclared {
                collection,
                location,
                name,
            } => self.remove(*collection, location.as_deref(), name).await,
        }
    }
}
