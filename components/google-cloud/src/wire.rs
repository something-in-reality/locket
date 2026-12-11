//! Google's APIs, as far as OAuth 2.0's token, Compute Engine's instances, addresses, networks,
//! firewall rules, images and operations, Cloud Storage's buckets, and BigQuery's queries.

use std::collections::BTreeMap;

use locket::http::Reason;
use serde::{Deserialize, Serialize};

/// A service account's key, as Google writes it as JSON.
#[derive(Deserialize)]
pub(crate) struct Key {
    pub(crate) client_email: String,
    pub(crate) private_key: String,
    pub(crate) token_uri: String,
}

/// An access token, as OAuth 2.0's token endpoint answers it.
#[derive(Deserialize)]
pub(crate) struct Token {
    pub(crate) access_token: String,
}

/// An error answer: of Google's APIs, or of OAuth 2.0's token endpoint.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Refusal {
    Api {
        error: ApiError,
    },
    OAuth {
        error: String,
        error_description: Option<String>,
    },
}

/// The error of an API's error answer.
#[derive(Debug, Deserialize)]
struct ApiError {
    message: String,
    /// Its canonical status: `RESOURCE_EXHAUSTED`.
    status: Option<String>,
    #[serde(default)]
    errors: Vec<ErrorReason>,
}

/// One reason of an API's error answer.
#[derive(Debug, Deserialize)]
struct ErrorReason {
    reason: Option<String>,
}

/// The canonical statuses of an error Google says to send again later.
const TRANSIENT_STATUSES: [&str; 2] = ["RESOURCE_EXHAUSTED", "UNAVAILABLE"];

/// The reasons of an error Google says to send again later: its rate limits, which it may
/// answer 403.
const TRANSIENT_REASONS: [&str; 2] = ["rateLimitExceeded", "userRateLimitExceeded"];

/// Returns the reason of an error answer's `body`: transient where Google's status or reason is
/// one it says to send again later.
pub(crate) fn reason(body: &[u8]) -> Option<Reason> {
    Some(match serde_json::from_slice(body).ok()? {
        Refusal::Api { error } => {
            let status = error
                .status
                .as_deref()
                .is_some_and(|status| TRANSIENT_STATUSES.contains(&status));
            let mut reasons = error
                .errors
                .iter()
                .filter_map(|reason| reason.reason.as_deref());
            let transient = status || reasons.any(|reason| TRANSIENT_REASONS.contains(&reason));
            Reason {
                message: error.message,
                transient,
            }
        }
        Refusal::OAuth {
            error,
            error_description,
        } => Reason {
            message: match error_description {
                Some(description) => format!("{error}: {description}"),
                None => error,
            },
            transient: false,
        },
    })
}

/// A Compute Engine operation.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Operation {
    pub(crate) status: String,
    pub(crate) self_link: String,
    pub(crate) error: Option<OperationErrors>,
}

/// The errors an operation ended with.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OperationErrors {
    pub(crate) errors: Vec<OperationError>,
}

/// One error an operation ended with.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OperationError {
    pub(crate) code: String,
    pub(crate) message: String,
}

impl Operation {
    /// The status of an operation that has ended.
    pub(crate) const DONE: &'static str = "DONE";

    /// Returns the message of the errors the operation ended with, if any: each
    /// `<code>: <message>`.
    pub(crate) fn failure(&self) -> Option<String> {
        let errors = &self.error.as_ref()?.errors;
        let errors: Vec<String> = errors
            .iter()
            .map(|error| format!("{}: {}", error.code, error.message))
            .collect();
        (!errors.is_empty()).then(|| errors.join("; "))
    }
}

/// A page of a list of Compute Engine's objects of every zone, by zone.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AggregatedInstances {
    #[serde(default)]
    pub(crate) items: BTreeMap<String, ScopedInstances>,
    pub(crate) next_page_token: Option<String>,
}

/// The instances of one zone.
#[derive(Debug, Deserialize)]
pub(crate) struct ScopedInstances {
    #[serde(default)]
    pub(crate) instances: Vec<Instance>,
}

/// A Compute Engine instance.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Instance {
    pub(crate) name: String,
    /// The link of its zone.
    pub(crate) zone: String,
    /// The link of its machine type.
    pub(crate) machine_type: String,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) metadata: Metadata,
    #[serde(default)]
    pub(crate) disks: Vec<AttachedDisk>,
    #[serde(default)]
    pub(crate) network_interfaces: Vec<NetworkInterface>,
}

/// An instance's metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Metadata {
    #[serde(default)]
    pub(crate) items: Vec<MetadataItem>,
}

/// One entry of an instance's metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MetadataItem {
    pub(crate) key: String,
    pub(crate) value: String,
}

/// A disk attached to an instance.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachedDisk {
    #[serde(default)]
    pub(crate) boot: bool,
    /// The link of the disk.
    pub(crate) source: Option<String>,
    /// Its size in GiB, as a decimal string.
    pub(crate) disk_size_gb: Option<String>,
}

/// A network interface of an instance.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NetworkInterface {
    #[serde(rename = "networkIP")]
    pub(crate) network_ip: Option<String>,
    #[serde(default)]
    pub(crate) access_configs: Vec<AccessConfig>,
    #[serde(default)]
    pub(crate) ipv6_access_configs: Vec<AccessConfig>,
}

/// An instance's external address.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AccessConfig {
    #[serde(rename = "natIP")]
    pub(crate) nat_ip: Option<String>,
    pub(crate) external_ipv6: Option<String>,
}

/// A page of a list of Compute Engine's disks of every zone, by zone.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AggregatedDisks {
    #[serde(default)]
    pub(crate) items: BTreeMap<String, ScopedDisks>,
    pub(crate) next_page_token: Option<String>,
}

/// The disks of one zone.
#[derive(Debug, Deserialize)]
pub(crate) struct ScopedDisks {
    #[serde(default)]
    pub(crate) disks: Vec<Disk>,
}

/// A Compute Engine disk, as far as the resource policies attached to it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Disk {
    pub(crate) name: String,
    /// The link of its zone.
    pub(crate) zone: String,
    /// The links of the resource policies attached to it.
    #[serde(default)]
    pub(crate) resource_policies: Vec<String>,
}

/// A page of a list of Compute Engine's resource policies of every region, by region.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AggregatedPolicies {
    #[serde(default)]
    pub(crate) items: BTreeMap<String, ScopedPolicies>,
    pub(crate) next_page_token: Option<String>,
}

/// The resource policies of one region.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScopedPolicies {
    #[serde(default)]
    pub(crate) resource_policies: Vec<ResourcePolicy>,
}

/// A Compute Engine resource policy, as far as its snapshot schedule.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResourcePolicy {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    /// The link of its region.
    pub(crate) region: String,
    pub(crate) self_link: String,
    pub(crate) snapshot_schedule_policy: Option<SnapshotSchedulePolicy>,
}

/// A resource policy's snapshot schedule: when it snapshots, and how long it keeps each.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SnapshotSchedulePolicy {
    pub(crate) schedule: Option<Cycle>,
    pub(crate) retention_policy: Option<Retention>,
}

/// When a snapshot schedule snapshots: every some hours, or every some days.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Cycle {
    pub(crate) hourly_schedule: Option<HourlyCycle>,
    pub(crate) daily_schedule: Option<DailyCycle>,
}

/// A cycle of hours.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HourlyCycle {
    pub(crate) hours_in_cycle: Option<i64>,
}

/// A cycle of days.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DailyCycle {
    pub(crate) days_in_cycle: Option<i64>,
}

/// How long a snapshot schedule keeps each snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Retention {
    pub(crate) max_retention_days: Option<i64>,
}

/// A page of a list of Compute Engine's addresses of every region, by region.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AggregatedAddresses {
    #[serde(default)]
    pub(crate) items: BTreeMap<String, ScopedAddresses>,
    pub(crate) next_page_token: Option<String>,
}

/// The addresses of one region.
#[derive(Debug, Deserialize)]
pub(crate) struct ScopedAddresses {
    #[serde(default)]
    pub(crate) addresses: Vec<Address>,
}

/// A reserved address.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Address {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    /// The IP address reserved, once it is.
    pub(crate) address: Option<String>,
    /// The link of its region; none for a global address.
    pub(crate) region: Option<String>,
}

/// A BigQuery query's answer, or a page of its results.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueryResults {
    #[serde(default)]
    pub(crate) job_reference: Option<JobReference>,
    #[serde(default)]
    pub(crate) job_complete: bool,
    #[serde(default)]
    pub(crate) rows: Vec<Row>,
    pub(crate) page_token: Option<String>,
}

/// The job a BigQuery query runs as.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JobReference {
    pub(crate) job_id: String,
    pub(crate) location: Option<String>,
}

/// A row of a BigQuery query's results: its cells in the order the query selects them.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Row {
    pub(crate) f: Vec<Cell>,
}

/// A cell of a row: its value as text, `None` for null.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Cell {
    pub(crate) v: Option<String>,
}

/// A page of a list of Compute Engine's images.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Images {
    #[serde(default)]
    pub(crate) items: Vec<Image>,
    pub(crate) next_page_token: Option<String>,
}

/// A Compute Engine image.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Image {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) architecture: Option<String>,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
}

/// A page of a list of Compute Engine's firewall rules.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Firewalls {
    #[serde(default)]
    pub(crate) items: Vec<Firewall>,
    pub(crate) next_page_token: Option<String>,
}

/// A Compute Engine firewall rule, as far as what it admits.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Firewall {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) allowed: Vec<Allowed>,
}

/// What a firewall rule admits of one protocol.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Allowed {
    #[serde(rename = "IPProtocol")]
    pub(crate) protocol: String,
    #[serde(default)]
    pub(crate) ports: Vec<String>,
}

/// A page of a list of Compute Engine's networks.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Networks {
    #[serde(default)]
    pub(crate) items: Vec<Network>,
    pub(crate) next_page_token: Option<String>,
}

/// A Compute Engine network, as far as whose it is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Network {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
}

/// A page of a list of Cloud Storage's buckets.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Buckets {
    #[serde(default)]
    pub(crate) items: Vec<Bucket>,
    pub(crate) next_page_token: Option<String>,
}

/// A Cloud Storage bucket.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bucket {
    pub(crate) name: String,
    pub(crate) location: String,
    pub(crate) storage_class: String,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
}
