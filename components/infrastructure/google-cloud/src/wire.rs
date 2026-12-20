//! The wire types of Google's APIs used here: the OAuth 2.0 token; Compute Engine's instances,
//! addresses, networks, firewall rules, images and operations; and Cloud Storage's buckets.

use std::collections::BTreeMap;

use infrastructure::http::{Answer, Reason};
use serde::Deserialize;

/// A service account's key, in the JSON format Google writes.
#[derive(Deserialize)]
pub(crate) struct Key {
    pub(crate) client_email: String,
    pub(crate) private_key: String,
    pub(crate) token_uri: String,
}

/// An access token, as returned by the OAuth 2.0 token endpoint.
#[derive(Deserialize)]
pub(crate) struct Token {
    pub(crate) access_token: String,
    /// The number of seconds the token is valid for once it is issued.
    pub(crate) expires_in: u64,
}

/// An error response from Google's APIs or from the OAuth 2.0 token endpoint.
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

/// The error in an API's error response.
#[derive(Debug, Deserialize)]
struct ApiError {
    message: String,
    /// The canonical status, such as `RESOURCE_EXHAUSTED`.
    status: Option<String>,
    #[serde(default)]
    errors: Vec<ErrorReason>,
}

/// One reason in an API's error response.
#[derive(Debug, Deserialize)]
struct ErrorReason {
    reason: Option<String>,
}

/// The canonical statuses of the errors with which Google refuses a request and says to retry
/// it later.
const REFUSED_STATUSES: [&str; 2] = ["RESOURCE_EXHAUSTED", "UNAVAILABLE"];

/// The reasons of the errors with which Google refuses a request and says to retry it later.
/// These are its rate limits, which it may report with status 403.
const REFUSED_REASONS: [&str; 2] = ["rateLimitExceeded", "userRateLimitExceeded"];

/// Returns the reason in the body of the error response `answer`. The reason is a refusal if
/// Google's status or reason is one with which it says to retry the request later.
pub(crate) fn reason(answer: &Answer) -> Option<Reason> {
    Some(match serde_json::from_slice(&answer.body).ok()? {
        Refusal::Api { error } => {
            let status = error
                .status
                .as_deref()
                .is_some_and(|status| REFUSED_STATUSES.contains(&status));
            let mut reasons = error
                .errors
                .iter()
                .filter_map(|reason| reason.reason.as_deref());
            let refused = status || reasons.any(|reason| REFUSED_REASONS.contains(&reason));
            Reason {
                message: error.message,
                refused,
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
            refused: false,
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

/// The errors reported by a finished operation.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OperationErrors {
    pub(crate) errors: Vec<OperationError>,
}

/// One error reported by a finished operation.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OperationError {
    pub(crate) code: String,
    pub(crate) message: String,
}

impl Operation {
    /// The status of a finished operation.
    pub(crate) const DONE: &'static str = "DONE";

    /// Returns a message listing the errors reported by the finished operation, each as
    /// `<code>: <message>`, or `None` if there are none.
    pub(crate) fn failure(&self) -> Option<String> {
        let errors = &self.error.as_ref()?.errors;
        let errors: Vec<String> = errors
            .iter()
            .map(|error| format!("{}: {}", error.code, error.message))
            .collect();
        (!errors.is_empty()).then(|| errors.join("; "))
    }
}

/// A page of a list of a workload identity pool's providers, each as Google returns it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Providers {
    #[serde(default)]
    pub(crate) workload_identity_pool_providers: Vec<serde_json::Value>,
    pub(crate) next_page_token: Option<String>,
}

/// An operation of Workload Identity Federation's API, a `google.longrunning.Operation`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Longrunning {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) done: bool,
    pub(crate) error: Option<Status>,
}

/// The error of a finished `google.longrunning.Operation`, a `google.rpc.Status`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Status {
    pub(crate) message: String,
}

/// A page of a list of Compute Engine instances in every zone, grouped by zone.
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
    /// The link of the instance's zone.
    pub(crate) zone: String,
    /// The link of the instance's machine type.
    pub(crate) machine_type: String,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) disks: Vec<AttachedDisk>,
    #[serde(default)]
    pub(crate) network_interfaces: Vec<NetworkInterface>,
}

/// A disk attached to an instance.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachedDisk {
    #[serde(default)]
    pub(crate) boot: bool,
    /// The link of the disk.
    pub(crate) source: Option<String>,
    /// The disk's size in GiB, as a decimal string.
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

/// A page of a list of Compute Engine disks in every zone, grouped by zone.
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

/// A Compute Engine disk, with only the fields needed to read its attached resource policies.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Disk {
    pub(crate) name: String,
    /// The link of the disk's zone.
    pub(crate) zone: String,
    /// The links of the resource policies attached to it.
    #[serde(default)]
    pub(crate) resource_policies: Vec<String>,
}

/// A page of a list of Compute Engine resource policies in every region, grouped by region.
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

/// A Compute Engine resource policy, with only the fields needed to read its snapshot schedule.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResourcePolicy {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    /// The link of the policy's region.
    pub(crate) region: String,
    pub(crate) self_link: String,
    pub(crate) snapshot_schedule_policy: Option<SnapshotSchedulePolicy>,
}

/// A resource policy's snapshot schedule: when it takes snapshots, and how long it keeps each.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SnapshotSchedulePolicy {
    pub(crate) schedule: Option<Cycle>,
    pub(crate) retention_policy: Option<Retention>,
}

/// When a snapshot schedule takes snapshots: every given number of hours or of days.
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

/// A page of a list of Compute Engine addresses in every region, grouped by region.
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
    /// The reserved IP address, once it is reserved.
    pub(crate) address: Option<String>,
    /// The link of the address's region, or `None` for a global address.
    pub(crate) region: Option<String>,
}

/// A page of a list of Compute Engine images.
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

/// A page of a list of Compute Engine firewall rules.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Firewalls {
    #[serde(default)]
    pub(crate) items: Vec<Firewall>,
    pub(crate) next_page_token: Option<String>,
}

/// A Compute Engine firewall rule, with only the fields needed to read what it admits.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Firewall {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) allowed: Vec<Allowed>,
}

/// The traffic of one protocol that a firewall rule admits.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Allowed {
    #[serde(rename = "IPProtocol")]
    pub(crate) protocol: String,
    #[serde(default)]
    pub(crate) ports: Vec<String>,
}

/// A page of a list of Compute Engine networks.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Networks {
    #[serde(default)]
    pub(crate) items: Vec<Network>,
    pub(crate) next_page_token: Option<String>,
}

/// A Compute Engine network, with only the fields needed to read its owner.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Network {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
}

/// A page of a list of Cloud Storage buckets.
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
