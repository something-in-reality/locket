//! `google_cloud`: a Compute Engine project's machines, one instance per cloud host of the
//! cluster, with the network, address and firewall rule each needs.
//!
//! An account is a project, `services/google-cloud/<project>/`, whose `default.toml` is empty: a
//! project declares nothing of its own. Its resources derive from the cluster's hosts that name
//! it ([`Host`], given by [`Declaration::with_hosts`](crate::Declaration::with_hosts)); without
//! them, as when the cluster fails to read, a project is not read. The provider's token,
//! `services/google-cloud/token.secret`, is a service account's key as JSON.
//!
//! Every object locket makes is named `locket…`, and a read lists only those: the network
//! `locket`, one per project, with a subnet in each region, MTU 1500; and per host
//! `locket-<host>`: an external premium address in the host's region, a firewall rule that admits
//! from anywhere the host's [`Port`]s, and the instance, on that network and address, tagged by its
//! name, with no service account and no metadata. A project serves one cluster: two clusters'
//! hosts in one project would each list the other's as undeclared.
//!
//! An instance boots the image [`Images`] gives for its host, the base image of its platform for
//! every host but the bootstrap's, which carries no credential and is shared: the project keeps
//! it as `locket-image-<digest>`, the digest of its store path, imported by the first creation
//! that needs it and deleted when another image of its architecture is imported, or with the
//! network. Its second disk is the host's credential as a FAT volume labelled `locket`
//! ([`Images::volume`]), which the host's system takes at its first boot and removes from the
//! volume; the wiped disk stays attached and is deleted with the instance. Each is staged as
//! `disk.raw` in a gzipped tar in the bucket `<project>-locket-<host>` of the host's region and
//! imported as an image, the volume's named `locket-<host>`; the volume's image, the upload and
//! the bucket are deleted once the instance is made. An interrupted creation leaves them, listed
//! as the host's `staging`, which `apply` removes, as the next creation of the instance does
//! first.
//!
//! An instance's machine type is set by stopping it, and its disk grows in place, its pool at the
//! next boot; a smaller disk, another zone or another architecture needs a new instance. A held
//! instance not running is started. Compute's own calls go through its SDK, its operations waited
//! on to their end; the staging bucket through Cloud Storage's JSON API over locket's client.
//!
//! ```toml
//! # services/google-cloud/acme-infra/default.toml, empty
//!
//! # clusters/home/cluster.toml
//! [hosts.forge]
//! system = { project = "acme-infra", zone = "us-central1-a", machine-type = "c4a-standard-4", disk = "100GiB" }
//! ports  = ["443/tcp"]
//! ```

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::ops::RangeInclusive;
use std::str::FromStr;
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use google_cloud_auth::credentials::{Credentials, service_account};
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::{
    self, AccessConfig, Address, AttachedDisk, AttachedDiskInitializeParams, DisksResizeRequest,
    Firewall, Instance, InstancesSetMachineTypeRequest, Network, NetworkInterface,
    ShieldedInstanceConfig, Tags,
};
use google_cloud_gax::error::Error as SdkError;
use google_cloud_gax::error::rpc::Code;
use google_cloud_gax::paginator::Paginator as _;

use serde::Deserialize;
use serde_json::{Value as Json, json};
use tokio::sync::OnceCell;

use crate::google;
use crate::http::{self, Call, Failure};
use crate::kind::{self, Effects, Info, Step};
use crate::plan::{Difference, Fields, Listed, Listing};
use crate::provider::Provider;
use crate::resource::Kind as ResourceKind;

mod staging;
#[cfg(test)]
mod tests;

/// The network every instance is on, one per project, and the prefix of every other name.
const NETWORK: &str = "locket";

/// Compute Engine's API.
const COMPUTE: &str = "https://compute.googleapis.com";

/// Cloud Storage's JSON API.
const STORAGE: &str = "https://storage.googleapis.com/";

/// How long an instance's creation has to finish: its image built, uploaded and imported, when the
/// project holds none.
const CREATION: Duration = Duration::from_secs(2 * 60 * 60);

/// A network's fields.
const AUTO_SUBNETS: &str = "autoCreateSubnetworks";
const MTU: &str = "mtu";

/// An address's fields.
const ADDRESS_TYPE: &str = "addressType";
const NETWORK_TIER: &str = "networkTier";

/// A firewall rule's fields.
const ALLOWED: &str = "allowed";
const SOURCE_RANGES: &str = "sourceRanges";
const TARGET_TAGS: &str = "targetTags";

/// An instance's fields.
const ZONE: &str = "zone";
const MACHINE_TYPE: &str = "machineType";
const DISK: &str = "diskSizeGb";
const ARCHITECTURE: &str = "architecture";
const STATUS: &str = "status";

/// The status a declared instance is held in.
const RUNNING: &str = "RUNNING";

/// The statuses of an instance on its way to [`RUNNING`], which agree with it.
const STARTING: [&str; 3] = [RUNNING, "PROVISIONING", "STAGING"];

/// The prefix of an image the project keeps for every host whose instance boots it, before its
/// digest.
const CACHED: &str = "locket-image-";

/// The machine series whose boot disk is Hyperdisk, which take no Persistent Disk.
const HYPERDISK: [&str; 9] = ["c4", "c4a", "c4d", "n4", "n4a", "n4d", "m4", "x4", "h4d"];

/// A Google Cloud resource of a project.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// The network `locket`.
    Network,
    /// The external address `name` in `region`.
    Address {
        /// The address's region.
        region: String,
        /// Its name.
        name: String,
    },
    /// The firewall rule `name`.
    Firewall {
        /// The rule's name.
        name: String,
    },
    /// The instance `name`.
    Instance {
        /// The instance's name.
        name: String,
    },
    /// The image `name`, with its upload and bucket, left by an interrupted creation of the
    /// instance of that name.
    Staging {
        /// The instance's name.
        name: String,
    },
}

impl Kind {
    /// Returns the cloud host whose instance this is: an instance's name without `locket-`.
    #[must_use]
    pub fn host(&self) -> Option<&str> {
        match self {
            Kind::Instance { name } => host(name),
            _ => None,
        }
    }
}

impl kind::Kind for Kind {
    fn info(&self) -> &'static Info {
        const NETWORK: Info = Info {
            replaced_by: &[AUTO_SUBNETS, MTU],
            effects: Effects {
                remove: "deletes the network and the images kept for new instances; Compute \
                         refuses while a firewall rule or an instance is on it",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Network)
        };
        const ADDRESS: Info = Info {
            replaced_by: &[ADDRESS_TYPE, NETWORK_TIER],
            effects: Effects {
                update: None,
                replace: "releases the IP address, then reserves another",
                remove: "releases the IP address",
            },
            ..Info::new(Step::Address)
        };
        const FIREWALL: Info = Info {
            effects: Effects {
                remove: "deletes the rule; the host's ports close",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Firewall)
        };
        const INSTANCE: Info = Info {
            replaced_by: &[ZONE, ARCHITECTURE],
            effects: Effects {
                update: Some("a machine type stops and starts it; a disk grows at its next boot"),
                replace: "deletes it with its disks, then creates it from the host's image",
                remove: "deletes the instance and its disks",
            },
            limit: CREATION,
            ..Info::new(Step::Instance)
        };
        const STAGING: Info = Info {
            effects: Effects {
                remove: "deletes the image and upload an interrupted creation left",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Staging)
        };
        match self {
            Kind::Network => &NETWORK,
            Kind::Address { .. } => &ADDRESS,
            Kind::Firewall { .. } => &FIREWALL,
            Kind::Instance { .. } => &INSTANCE,
            Kind::Staging { .. } => &STAGING,
        }
    }

    /// Returns whether `held` agrees with `declared`: a declared running instance by any status
    /// of [`STARTING`], and any other value by equality.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (self, field) {
            (Kind::Instance { .. }, STATUS) => held
                .and_then(Json::as_str)
                .is_some_and(|status| STARTING.contains(&status)),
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
    /// Writes `network/locket`, `address/<region>/<name>`, `firewall/<name>`,
    /// `instance/<name>` or `staging/<name>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Network => write!(f, "network/{NETWORK}"),
            Kind::Address { region, name } => write!(f, "address/{region}/{name}"),
            Kind::Firewall { name } => write!(f, "firewall/{name}"),
            Kind::Instance { name } => write!(f, "instance/{name}"),
            Kind::Staging { name } => write!(f, "staging/{name}"),
        }
    }
}

/// `<project>/default.toml`, empty, with the cluster's hosts in the project once
/// [`Declaration::with_hosts`](crate::Declaration::with_hosts) gave them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Project {
    /// The hosts; `None` before the cluster's are given.
    #[serde(skip)]
    pub(crate) hosts: Option<Vec<Host>>,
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
    type Err = String;

    /// Reads `<region>-<letter>`: a region of lower-case words joined by `-`, ending in a digit,
    /// and one lower-case letter.
    fn from_str(text: &str) -> Result<Zone, String> {
        let refused =
            || format!("invalid zone `{text}`: expected `<region>-<letter>`, as `us-central1-a`");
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
    type Error = String;

    fn try_from(text: String) -> Result<Zone, String> {
        text.parse()
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A transport protocol a host serves on.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display, strum::EnumString,
)]
#[strum(serialize_all = "lowercase")]
pub enum Protocol {
    /// TCP.
    Tcp,
    /// UDP.
    Udp,
}

/// A port, or a range of ports, a host serves to the internet on: `<port>[-<port>]/<tcp|udp>`, as
/// `443/tcp` or `60000-61000/udp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Port {
    protocol: Protocol,
    first: u16,
    last: u16,
}

impl Port {
    /// Returns the port `port` of `protocol`.
    #[must_use]
    pub fn new(protocol: Protocol, port: u16) -> Port {
        Port {
            protocol,
            first: port,
            last: port,
        }
    }

    /// Returns its protocol.
    #[must_use]
    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// Returns its ports, first to last.
    #[must_use]
    pub fn ports(&self) -> RangeInclusive<u16> {
        self.first..=self.last
    }

    /// Returns it as a firewall rule's allowed entry is read: `<protocol>:<port>[-<port>]`.
    fn allowed(&self) -> String {
        format!("{}:{}", self.protocol, self.range())
    }

    /// Returns its ports as Compute writes them: `<port>` or `<first>-<last>`.
    fn range(&self) -> String {
        if self.first == self.last {
            self.first.to_string()
        } else {
            format!("{}-{}", self.first, self.last)
        }
    }
}

impl FromStr for Port {
    type Err = String;

    fn from_str(text: &str) -> Result<Port, String> {
        let refused =
            || format!("invalid port `{text}`: expected `<port>[-<port>]/<tcp|udp>`, as `443/tcp`");
        let (ports, protocol) = text.split_once('/').ok_or_else(refused)?;
        let protocol: Protocol = protocol.parse().map_err(|_| refused())?;
        let number = |text: &str| text.parse::<u16>().ok().filter(|port| *port > 0);
        let (first, last) = match ports.split_once('-') {
            Some((first, last)) => (number(first), number(last)),
            None => (number(ports), number(ports)),
        };
        match (first, last) {
            (Some(first), Some(last)) if first <= last => Ok(Port {
                protocol,
                first,
                last,
            }),
            _ => Err(refused()),
        }
    }
}

impl TryFrom<String> for Port {
    type Error = String;

    fn try_from(text: String) -> Result<Port, String> {
        text.parse()
    }
}

impl fmt::Display for Port {
    /// Writes `<port>[-<port>]/<protocol>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.range(), self.protocol)
    }
}

/// A machine's architecture, as Compute names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display)]
pub enum Architecture {
    /// 64-bit ARM.
    #[strum(serialize = "ARM64")]
    Arm64,
    /// 64-bit x86.
    #[strum(serialize = "X86_64")]
    X86_64,
}

/// A cloud host as its project's resources derive from it: its name, the project and zone its
/// instance is in, its machine type, the size of its disk in GiB, its architecture, and the ports
/// its firewall rule admits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// The host's name.
    pub name: String,
    /// Its project: an account of `services/google-cloud/`.
    pub project: String,
    /// Its instance's zone.
    pub zone: Zone,
    /// Its instance's machine type, as `c4a-standard-4`.
    pub machine_type: String,
    /// Its boot disk's size, in GiB.
    pub disk: u64,
    /// Its system's architecture.
    pub architecture: Architecture,
    /// What its firewall rule admits from anywhere.
    pub ports: Vec<Port>,
}

/// The image a new instance of a host boots, as [`Images::image`] evaluates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootImage {
    /// The digest of the image's store path, which names it in the project.
    pub digest: String,
    /// Why this machine cannot give the image's disk, with the remedy; `None` when it can.
    pub unavailable: Option<String>,
}

/// An error of the source of the hosts' disks.
type ImageError = Box<dyn std::error::Error + Send + Sync>;

/// The source of each cloud host's disks: the image its instance boots, which carries no
/// credential, and the volume that carries its credential.
pub trait Images {
    /// Evaluates the image a new instance of the host `host` boots.
    fn image<'a>(&'a self, host: &'a str) -> LocalBoxFuture<'a, Result<BootImage, ImageError>>;

    /// Returns the disk of that image, built: a raw GPT disk, open for reading.
    fn disk<'a>(&'a self, host: &'a str) -> LocalBoxFuture<'a, Result<File, ImageError>>;

    /// Returns the host's credential as a FAT volume labelled `locket`, open for reading, which
    /// nothing else holds.
    fn volume<'a>(&'a self, host: &'a str) -> LocalBoxFuture<'a, Result<File, ImageError>>;
}

/// Returns the name of `host`'s address, firewall rule, instance and staging image:
/// `locket-<host>`.
fn named(host: &str) -> String {
    format!("{NETWORK}-{host}")
}

/// Returns the name the project keeps the image of store path digest `digest` under:
/// `locket-image-<digest>`.
fn cached(digest: &str) -> String {
    format!("{CACHED}{digest}")
}

/// Returns whether `name` is an image's [`cached`] name: `locket-image-` and 32 characters of
/// nix's base32.
fn is_cached(name: &str) -> bool {
    name.strip_prefix(CACHED).is_some_and(|digest| {
        digest.len() == 32
            && digest
                .chars()
                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase() && !"eotu".contains(c))
    })
}

/// Returns the host an object named `name` is of: `name` without `locket-`.
fn host(name: &str) -> Option<&str> {
    name.strip_prefix(NETWORK)?.strip_prefix('-')
}

/// Returns the last segment of `link`, a Compute URL or a bare name.
fn last(link: &str) -> &str {
    link.rsplit('/').next().unwrap_or(link)
}

/// Returns the region of `zone`, a zone's name.
fn region(zone: &str) -> &str {
    zone.rsplit_once('-').map_or(zone, |(region, _)| region)
}

/// Returns `ports` as a firewall rule's `allowed` is compared: each `<protocol>:<ports>`,
/// sorted.
fn allowed<'a>(ports: impl IntoIterator<Item = &'a Port>) -> Json {
    let mut allowed: Vec<String> = ports.into_iter().map(Port::allowed).collect();
    allowed.sort();
    allowed.dedup();
    Json::from(allowed)
}

/// Returns the bucket the instance of `host` in `project` is staged in,
/// `<project>-locket-<host>`, or why Cloud Storage refuses it: a name longer than 63 characters.
fn bucket(project: &str, host: &str) -> Result<String, String> {
    let bucket = format!("{project}-{}", named(host));
    if bucket.len() > 63 {
        return Err(format!(
            "invalid host `{host}` of project `{project}`: its staging bucket `{bucket}` is longer \
             than 63 characters"
        ));
    }
    Ok(bucket)
}

/// Returns the resources `hosts` declare in `project`, with their fields: the network, when one
/// names it, and each host's address, firewall rule and instance.
///
/// # Errors
///
/// [`Error::Declared`](crate::Error::Declared) when a host's staging bucket is refused
/// ([`bucket`]).
pub(crate) fn resources(project: &str, hosts: &[Host]) -> crate::Result<Vec<(Kind, Fields<Json>)>> {
    let fields = |value: Json| -> Fields<Json> {
        serde_json::from_value(value).expect("an object's fields")
    };
    let mut resources = Vec::new();
    for host in hosts {
        bucket(project, &host.name).map_err(crate::Error::declared)?;
        let name = named(&host.name);
        resources.push((
            Kind::Address {
                region: host.zone.region().to_owned(),
                name: name.clone(),
            },
            fields(json!({ ADDRESS_TYPE: "EXTERNAL", NETWORK_TIER: "PREMIUM" })),
        ));
        resources.push((
            Kind::Firewall { name: name.clone() },
            fields(json!({
                ALLOWED: allowed(&host.ports),
                SOURCE_RANGES: ["0.0.0.0/0"],
                TARGET_TAGS: [name],
            })),
        ));
        resources.push((
            Kind::Instance { name },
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
    machine_types: client::MachineTypes,
}

/// One project's client: its name, the service account's credentials, Compute's and Cloud
/// Storage's endpoints, the SDK's clients once built, locket's HTTP client, the source of its
/// hosts' disks, when given, and the lock one creation at a time holds while it takes the image
/// its instance boots.
pub(crate) struct Client<'a> {
    project: String,
    credentials: Credentials,
    compute: String,
    storage: String,
    sdk: OnceCell<Sdk>,
    http: reqwest::Client,
    images: Option<&'a dyn Images>,
    importing: tokio::sync::Mutex<()>,
}

impl fmt::Debug for Client<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("google_cloud::Client")
            .field("project", &self.project)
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
    /// Returns the client of `project`, authenticated by the service account key `key`, whose
    /// hosts' disks `images` gives, when given.
    ///
    /// # Errors
    ///
    /// [`google::refused`] when `key` is not a service account's key as JSON.
    pub(crate) fn new(
        project: &str,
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
        Ok(Client::at(project, credentials, (COMPUTE, STORAGE), images))
    }

    /// Returns the client of `project` with `credentials`, against Compute at `compute` and Cloud
    /// Storage at `storage`, whose hosts' disks `images` gives, when given. The SDK's HTTP client
    /// takes rustls's default provider, which this installs as ring.
    pub(crate) fn at(
        project: &str,
        credentials: Credentials,
        (compute, storage): (&str, &str),
        images: Option<&'a dyn Images>,
    ) -> Client<'a> {
        http::install_ring();
        Client {
            project: project.to_owned(),
            credentials,
            compute: compute.to_owned(),
            storage: storage.to_owned(),
            sdk: OnceCell::new(),
            http: http::client(),
            images,
            importing: tokio::sync::Mutex::new(()),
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
                    machine_types: built!(client::MachineTypes, credentials, endpoint),
                })
            })
            .await
    }

    /// Returns the network `locket`, when the project holds it.
    async fn networks(&self) -> Call<Vec<Listed>> {
        let mut pages = self
            .sdk()
            .await?
            .networks
            .list()
            .set_project(&self.project)
            .by_page();
        let mut listed = Vec::new();
        while let Some(page) = pages.next().await {
            let page = called(page)?;
            listed.extend(
                page.items
                    .into_iter()
                    .filter(|network| network.name.as_deref() == Some(NETWORK))
                    .map(network),
            );
        }
        Ok(listed)
    }

    /// Returns each address `locket-…` of every region.
    async fn addresses(&self) -> Call<Vec<Listed>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk
            .addresses
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut listed = Vec::new();
        while let Some(page) = pages.next().await {
            let page = called(page)?;
            let addresses = page.items.into_values().flat_map(|scoped| scoped.addresses);
            listed.extend(addresses.filter_map(address));
        }
        Ok(listed)
    }

    /// Returns each firewall rule `locket-…`.
    async fn firewalls(&self) -> Call<Vec<Listed>> {
        let mut pages = self
            .sdk()
            .await?
            .firewalls
            .list()
            .set_project(&self.project)
            .by_page();
        let mut listed = Vec::new();
        while let Some(page) = pages.next().await {
            listed.extend(called(page)?.items.into_iter().filter_map(firewall));
        }
        Ok(listed)
    }

    /// Returns each instance `locket-…` of every zone.
    async fn instances(&self) -> Call<Vec<Listed>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk
            .instances
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut listed = Vec::new();
        while let Some(page) = pages.next().await {
            let page = called(page)?;
            let instances = page.items.into_values().flat_map(|scoped| scoped.instances);
            listed.extend(instances.filter_map(instance));
        }
        Ok(listed)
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

    /// Returns the instance `name` in `zone` as held.
    async fn instance(&self, zone: &str, name: &str) -> Call<Listed> {
        let held = self
            .sdk()
            .await?
            .instances
            .get()
            .set_project(&self.project)
            .set_zone(zone)
            .set_instance(name)
            .send()
            .await;
        instance(called(held)?)
            .ok_or_else(|| Failure::Unknown(format!("instance `{name}` unnamed")))
    }

    /// Creates the instance `name` with `fields`: checks its machine type's architecture, reads
    /// its address, clears a leftover staging, takes the image its host boots from the project or
    /// imports it ([`Client::boot_image`]), stages its host's credential volume, creates it from
    /// both, and deletes what was staged, also when the creation fails.
    async fn create_instance(&self, name: &str, fields: &Fields<Json>) -> Call<Listed> {
        let text = |field: &str| {
            fields
                .get(field)
                .and_then(Json::as_str)
                .ok_or_else(|| Failure::Refused(format!("`{field}` of instance `{name}` missing")))
        };
        let (zone, machine_type, architecture) =
            (text(ZONE)?, text(MACHINE_TYPE)?, text(ARCHITECTURE)?);
        let disk = fields
            .get(DISK)
            .and_then(Json::as_u64)
            .ok_or_else(|| Failure::Refused(format!("`{DISK}` of instance `{name}` missing")))?;
        let host = host(name)
            .ok_or_else(|| Failure::Refused(format!("instance `{name}` names no host")))?;
        let sdk = self.sdk().await?;
        let held = sdk
            .machine_types
            .get()
            .set_project(&self.project)
            .set_zone(zone)
            .set_machine_type(machine_type)
            .send()
            .await;
        if let Some(held) = called(held)?
            .architecture
            .and_then(|held| held.name().map(str::to_owned))
            && held != architecture
        {
            return Err(Failure::Refused(format!(
                "machine type `{machine_type}` is {held}; host `{host}` is {architecture}"
            )));
        }
        let ip = sdk
            .addresses
            .get()
            .set_project(&self.project)
            .set_region(region(zone))
            .set_address(name)
            .send()
            .await;
        let ip = called(ip)?
            .address
            .ok_or_else(|| Failure::Unknown(format!("address `{name}` holds no IP address")))?;
        self.unstage(name).await?;
        let created = async {
            let images = self
                .images
                .ok_or_else(|| Failure::Refused(format!("no image of host `{host}` is given")))?;
            let boot = self
                .boot_image(images, name, region(zone), architecture, disk)
                .await?;
            let volume = images
                .volume(host)
                .await
                .map_err(|error| Failure::Refused(format!("{error:#}")))?;
            let (disk_type, smallest) = disk_type(machine_type);
            let volume = self
                .stage(name, name, region(zone), volume, None, smallest)
                .await?;
            let disk_type = format!("zones/{zone}/diskTypes/{disk_type}");
            let size = |gib: u64| i64::try_from(gib).unwrap_or(i64::MAX);
            let body = Instance::new()
                .set_name(name)
                .set_machine_type(format!("zones/{zone}/machineTypes/{machine_type}"))
                .set_disks([
                    AttachedDisk::new()
                        .set_boot(true)
                        .set_auto_delete(true)
                        .set_initialize_params(
                            AttachedDiskInitializeParams::new()
                                .set_disk_name(name)
                                .set_disk_size_gb(size(disk))
                                .set_disk_type(&disk_type)
                                .set_source_image(boot),
                        ),
                    AttachedDisk::new()
                        .set_auto_delete(true)
                        .set_device_name(NETWORK)
                        .set_initialize_params(
                            AttachedDiskInitializeParams::new()
                                .set_disk_size_gb(size(smallest))
                                .set_disk_type(&disk_type)
                                .set_source_image(volume),
                        ),
                ])
                .set_network_interfaces([NetworkInterface::new()
                    .set_network(format!("global/networks/{NETWORK}"))
                    .set_nic_type(model::network_interface::NicType::Gvnic)
                    .set_access_configs([AccessConfig::new()
                        .set_name("external")
                        .set_type(model::access_config::Type::OneToOneNat)
                        .set_nat_ip(ip)
                        .set_network_tier(model::access_config::NetworkTier::Premium)])])
                .set_tags(Tags::new().set_items([name]))
                .set_shielded_instance_config(
                    ShieldedInstanceConfig::new().set_enable_secure_boot(false),
                );
            let insert = sdk
                .instances
                .insert()
                .set_project(&self.project)
                .set_zone(zone)
                .set_body(body);
            self.done(insert.poller()).await
        }
        .await;
        let unstaged = self.unstage(name).await;
        created?;
        unstaged?;
        self.instance(zone, name).await
    }

    /// Sets the instance held as `held` to `fields`: grows its disk, sets its machine type with it
    /// stopped and starts it, and starts it when it is not running.
    async fn update_instance(&self, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        let (zone, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("instance `{}` has no zone", held.id)))?;
        let sdk = self.sdk().await?;
        if let Some(size) = fields.get(DISK).and_then(Json::as_i64) {
            let resize = sdk
                .disks
                .resize()
                .set_project(&self.project)
                .set_zone(zone)
                .set_disk(name)
                .set_body(DisksResizeRequest::new().set_size_gb(size));
            self.done(resize.poller()).await?;
        }
        let machine_type = fields.get(MACHINE_TYPE).and_then(Json::as_str);
        if let Some(machine_type) = machine_type {
            let stop = sdk
                .instances
                .stop()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name);
            self.done(stop.poller()).await?;
            let set = sdk
                .instances
                .set_machine_type()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name)
                .set_body(
                    InstancesSetMachineTypeRequest::new()
                        .set_machine_type(format!("zones/{zone}/machineTypes/{machine_type}")),
                );
            self.done(set.poller()).await?;
        }
        if machine_type.is_some() || fields.contains_key(STATUS) {
            let start = sdk
                .instances
                .start()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name);
            self.done(start.poller()).await?;
        }
        self.instance(zone, name).await
    }
}

/// Returns the disk type of a disk of `machine_type`, with the smallest size in GiB it takes:
/// Hyperdisk Balanced, 4 GiB, for a series of [`HYPERDISK`], and otherwise balanced Persistent
/// Disk, 10 GiB.
fn disk_type(machine_type: &str) -> (&'static str, u64) {
    let series = machine_type.split('-').next().unwrap_or_default();
    if HYPERDISK.contains(&series) {
        ("hyperdisk-balanced", 4)
    } else {
        ("pd-balanced", 10)
    }
}

/// Returns the network as the plan holds it.
fn network(network: Network) -> Listed {
    Listed {
        kind: ResourceKind::GoogleCloud(Kind::Network),
        id: String::from(NETWORK),
        fields: Fields::from([
            (
                String::from(AUTO_SUBNETS),
                Json::from(network.auto_create_subnetworks.unwrap_or_default()),
            ),
            (String::from(MTU), Json::from(network.mtu.unwrap_or(1460))),
        ]),
    }
}

/// Returns the address as the plan holds it, when locket named it, with its IP address.
fn address(address: Address) -> Option<Listed> {
    let name = address.name.filter(|name| host(name).is_some())?;
    let region = last(address.region.as_deref().unwrap_or_default()).to_owned();
    let name_of = |value: Option<&str>| Json::from(value.unwrap_or_default());
    Some(Listed {
        id: format!("{region}/{name}"),
        kind: ResourceKind::GoogleCloud(Kind::Address { region, name }),
        fields: Fields::from([
            (
                String::from(ADDRESS_TYPE),
                name_of(address.address_type.as_ref().and_then(|value| value.name())),
            ),
            (
                String::from(NETWORK_TIER),
                name_of(address.network_tier.as_ref().and_then(|value| value.name())),
            ),
            (String::from("address"), name_of(address.address.as_deref())),
        ]),
    })
}

/// Returns the firewall rule as the plan holds it, when locket named it.
fn firewall(firewall: Firewall) -> Option<Listed> {
    let name = firewall.name.filter(|name| host(name).is_some())?;
    let entries = firewall.allowed.iter().flat_map(|allowed| {
        let protocol = allowed.ip_protocol.clone().unwrap_or_default();
        let ports = if allowed.ports.is_empty() {
            vec![String::from("all")]
        } else {
            allowed.ports.clone()
        };
        ports
            .into_iter()
            .map(move |ports| format!("{protocol}:{ports}"))
    });
    let mut entries: Vec<String> = entries.collect();
    entries.sort();
    let sorted = |mut values: Vec<String>| {
        values.sort();
        Json::from(values)
    };
    Some(Listed {
        id: name.clone(),
        kind: ResourceKind::GoogleCloud(Kind::Firewall { name }),
        fields: Fields::from([
            (String::from(ALLOWED), Json::from(entries)),
            (String::from(SOURCE_RANGES), sorted(firewall.source_ranges)),
            (String::from(TARGET_TAGS), sorted(firewall.target_tags)),
        ]),
    })
}

/// Returns the instance as the plan holds it, when locket named it: its zone, machine type,
/// boot disk's size and architecture, and status.
fn instance(instance: Instance) -> Option<Listed> {
    let name = instance.name.filter(|name| host(name).is_some())?;
    let zone = last(instance.zone.as_deref().unwrap_or_default()).to_owned();
    let boot = instance.disks.iter().find(|disk| disk.boot == Some(true));
    let mut fields = Fields::from([
        (String::from(ZONE), Json::from(zone.clone())),
        (
            String::from(MACHINE_TYPE),
            Json::from(last(instance.machine_type.as_deref().unwrap_or_default())),
        ),
        (
            String::from(STATUS),
            Json::from(
                instance
                    .status
                    .as_ref()
                    .and_then(|status| status.name())
                    .unwrap_or_default(),
            ),
        ),
    ]);
    if let Some(size) = boot.and_then(|disk| disk.disk_size_gb) {
        fields.insert(String::from(DISK), Json::from(size));
    }
    if let Some(architecture) = boot
        .and_then(|disk| disk.architecture.as_ref())
        .and_then(|architecture| architecture.name())
    {
        fields.insert(String::from(ARCHITECTURE), Json::from(architecture));
    }
    Some(Listed {
        id: format!("{zone}/{name}"),
        kind: ResourceKind::GoogleCloud(Kind::Instance { name }),
        fields,
    })
}

impl Provider for Client<'_> {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::GoogleCloud(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists the network `locket`, and each address, firewall rule and instance `locket-…`, and
    /// what interrupted creations staged. Fails each instance of `scope` the project does not
    /// hold whose image this machine cannot give ([`BootImage::unavailable`]) and the project
    /// does not keep, so nothing is made for it.
    async fn read(&self, scope: &[&Kind]) -> Call<Listing> {
        let (networks, addresses, firewalls, instances, images) = futures_util::try_join!(
            self.networks(),
            self.addresses(),
            self.firewalls(),
            self.instances(),
            self.images(),
        )?;
        let staged = self.staged(&images).await?;
        let mut failed = Vec::new();
        if let Some(source) = self.images {
            let held = |kind: &Kind| {
                let kind = ResourceKind::GoogleCloud(kind.clone());
                instances.iter().any(|listed| listed.kind == kind)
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
                let image = source.image(host).await.map_err(|error| {
                    Failure::Refused(format!(
                        "failed to evaluate the image of host `{host}`: {error:#}"
                    ))
                })?;
                let name = cached(&image.digest);
                if let Some(why) = image.unavailable.filter(|_| !kept(&name)) {
                    let refused = format!(
                        "cannot give the image of host `{host}`: project `{}` keeps no `{name}`, \
                         and {why}",
                        self.project
                    );
                    let kind = ResourceKind::GoogleCloud((*kind).clone());
                    failed.push((kind, Failure::Refused(refused)));
                }
            }
        }
        let listed = [networks, addresses, firewalls, instances, staged];
        Ok(Listing {
            failed,
            ..Listing::from(listed.into_iter().flatten().collect::<Vec<_>>())
        })
    }

    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        let sdk = self.sdk().await?;
        let project = &self.project;
        match kind {
            Kind::Network => {
                let body = Network::new()
                    .set_name(NETWORK)
                    .set_auto_create_subnetworks(true)
                    .set_mtu(1500);
                let insert = sdk.networks.insert().set_project(project).set_body(body);
                self.done(insert.poller()).await?;
                let held = sdk.networks.get().set_project(project).set_network(NETWORK);
                Ok(network(called(held.send().await)?))
            }
            Kind::Address { region, name } => {
                let body = Address::new()
                    .set_name(name)
                    .set_address_type(model::address::AddressType::External)
                    .set_network_tier(model::address::NetworkTier::Premium);
                let insert = sdk
                    .addresses
                    .insert()
                    .set_project(project)
                    .set_region(region)
                    .set_body(body);
                self.done(insert.poller()).await?;
                let held = sdk
                    .addresses
                    .get()
                    .set_project(project)
                    .set_region(region)
                    .set_address(name);
                address(called(held.send().await)?)
                    .ok_or_else(|| Failure::Unknown(format!("address `{name}` unnamed")))
            }
            Kind::Firewall { name } => {
                let body = rule(fields)?
                    .set_name(name)
                    .set_network(format!("global/networks/{NETWORK}"))
                    .set_direction(model::firewall::Direction::Ingress);
                let insert = sdk.firewalls.insert().set_project(project).set_body(body);
                self.done(insert.poller()).await?;
                self.firewall(name).await
            }
            Kind::Instance { name } => self.create_instance(name, fields).await,
            Kind::Staging { .. } => {
                unreachable!("staging is listed and never declared: the plan creates none")
            }
        }
    }

    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        match kind {
            Kind::Firewall { name } => {
                let patch = self
                    .sdk()
                    .await?
                    .firewalls
                    .patch()
                    .set_project(&self.project)
                    .set_firewall(name)
                    .set_body(rule(fields)?);
                self.done(patch.poller()).await?;
                self.firewall(name).await
            }
            Kind::Instance { .. } => self.update_instance(held, fields).await,
            Kind::Network | Kind::Address { .. } => {
                unreachable!("every field of `{kind}` only a new one takes (`Info::replaced_by`)")
            }
            Kind::Staging { .. } => {
                unreachable!("staging is listed and never declared: the plan updates none")
            }
        }
    }

    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        let sdk = self.sdk().await?;
        let project = &self.project;
        let scoped = || {
            id.split_once('/')
                .ok_or_else(|| Failure::Refused(format!("`{kind}` held as `{id}` has no scope")))
        };
        match kind {
            Kind::Network => {
                let delete = sdk.networks.delete().set_project(project).set_network(id);
                self.done(delete.poller()).await?;
                self.delete_cached().await
            }
            Kind::Address { .. } => {
                let (region, name) = scoped()?;
                let delete = sdk
                    .addresses
                    .delete()
                    .set_project(project)
                    .set_region(region)
                    .set_address(name);
                self.done(delete.poller()).await
            }
            Kind::Firewall { .. } => {
                let delete = sdk.firewalls.delete().set_project(project).set_firewall(id);
                self.done(delete.poller()).await
            }
            Kind::Instance { .. } => {
                let (zone, name) = scoped()?;
                let delete = sdk
                    .instances
                    .delete()
                    .set_project(project)
                    .set_zone(zone)
                    .set_instance(name);
                self.done(delete.poller()).await
            }
            Kind::Staging { name } => self.unstage(name).await,
        }
    }
}

impl Client<'_> {
    /// Returns the firewall rule `name` as held.
    async fn firewall(&self, name: &str) -> Call<Listed> {
        let held = self
            .sdk()
            .await?
            .firewalls
            .get()
            .set_project(&self.project)
            .set_firewall(name)
            .send()
            .await;
        firewall(called(held)?)
            .ok_or_else(|| Failure::Unknown(format!("firewall `{name}` unnamed")))
    }
}

/// Returns the firewall rule that sets `fields`, each of `allowed`, `sourceRanges` and
/// `targetTags` they hold.
fn rule(fields: &Fields<Json>) -> Call<Firewall> {
    let strings = |field: &str| -> Call<Option<Vec<String>>> {
        fields
            .get(field)
            .map(|value| {
                serde_json::from_value(value.clone()).map_err(|_| {
                    Failure::Refused(format!("invalid `{field}`: not a list of strings"))
                })
            })
            .transpose()
    };
    let mut rule = Firewall::new();
    if let Some(allowed) = strings(ALLOWED)? {
        let mut by_protocol: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for entry in allowed {
            let (protocol, ports) = entry
                .split_once(':')
                .ok_or_else(|| Failure::Refused(format!("invalid `{ALLOWED}` entry `{entry}`")))?;
            by_protocol
                .entry(protocol.to_owned())
                .or_default()
                .push(ports.to_owned());
        }
        rule = rule.set_allowed(by_protocol.into_iter().map(|(protocol, ports)| {
            model::firewall::Allowed::new()
                .set_ip_protocol(protocol)
                .set_ports(ports)
        }));
    }
    if let Some(ranges) = strings(SOURCE_RANGES)? {
        rule = rule.set_source_ranges(ranges);
    }
    if let Some(tags) = strings(TARGET_TAGS)? {
        rule = rule.set_target_tags(tags);
    }
    Ok(rule)
}
