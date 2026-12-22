//! The wire types of Google's APIs used here: the OAuth 2.0 token; Compute Engine's instances,
//! addresses, networks, firewall rules, images and operations; and Cloud Storage's buckets.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use infrastructure::http::{Answer, Means, Reason};
use serde::de::{self, DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Deserializer, Serialize};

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
                means: if refused {
                    Means::Refused
                } else {
                    Means::Failed
                },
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
            means: Means::Failed,
        },
    })
}

/// A page of one of Google's lists: its items, and the token of the next page if another
/// follows. The items of a workload identity pool's providers are named for them.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Page<I> {
    #[serde(default, alias = "workloadIdentityPoolProviders")]
    pub(crate) items: I,
    pub(crate) next_page_token: Option<String>,
}

/// The items of a page of a list: a list, or the lists of the scopes of an aggregated list.
pub(crate) trait Items: Default + DeserializeOwned {
    /// An item.
    type Item;

    /// Returns the items, in order.
    fn into_items(self) -> Vec<Self::Item>;
}

impl<T: DeserializeOwned> Items for Vec<T> {
    type Item = T;

    fn into_items(self) -> Vec<T> {
        self
    }
}

/// The items of a page of an aggregated list of Compute Engine, by scope: a zone or a region.
pub(crate) type Aggregated<T> = BTreeMap<String, Scope<T>>;

impl<T: DeserializeOwned> Items for Aggregated<T> {
    type Item = T;

    fn into_items(self) -> Vec<T> {
        self.into_values().flat_map(|scope| scope.0).collect()
    }
}

/// The items of one scope of an aggregated list: the list its object names for the collection,
/// beside a `warning` where the scope has none.
#[derive(Debug)]
pub(crate) struct Scope<T>(Vec<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Scope<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Scope<T>, D::Error> {
        /// Reads the fields of a scope's object.
        struct Fields<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Fields<T> {
            type Value = Scope<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the object of a scope of an aggregated list")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut fields: A) -> Result<Scope<T>, A::Error> {
                let mut items = Vec::new();
                while let Some(field) = fields.next_key::<String>()? {
                    if field == "warning" {
                        fields.next_value::<IgnoredAny>()?;
                    } else {
                        items.extend(fields.next_value::<Vec<T>>()?);
                    }
                }
                Ok(Scope(items))
            }
        }

        deserializer.deserialize_map(Fields(PhantomData))
    }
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

/// A Compute Engine instance.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Instance {
    pub(crate) name: String,
    /// The link of the instance's zone.
    pub(crate) zone: String,
    /// The link of the instance's machine type.
    pub(crate) machine_type: String,
    /// The state of the instance's life, such as `RUNNING`, or `TERMINATED` once it is stopped.
    #[serde(default)]
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) disks: Vec<AttachedDisk>,
}

/// A disk attached to an instance.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachedDisk {
    #[serde(default)]
    pub(crate) boot: bool,
    /// The disk's size in GiB, as a decimal string.
    pub(crate) disk_size_gb: Option<String>,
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

/// A Compute Engine image.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Image {
    pub(crate) name: String,
    pub(crate) status: Option<String>,
    pub(crate) architecture: Option<String>,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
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

/// A Compute Engine network, with only the fields needed to read its owner.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Network {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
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

/// The body that creates a Cloud Storage bucket whose objects are accessible only through IAM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NewBucket {
    pub(crate) name: String,
    pub(crate) location: String,
    /// The default storage class, or Cloud Storage's default if `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) storage_class: Option<String>,
    pub(crate) labels: BTreeMap<&'static str, String>,
    pub(crate) iam_configuration: IamConfiguration,
}

/// A bucket's access: uniform, through IAM alone, and never public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IamConfiguration {
    pub(crate) uniform_bucket_level_access: Enabled,
    /// `enforced`.
    pub(crate) public_access_prevention: &'static str,
}

/// Whether a feature is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Enabled {
    pub(crate) enabled: bool,
}
