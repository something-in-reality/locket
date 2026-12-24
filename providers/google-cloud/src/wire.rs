//! The wire types of Google's APIs.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use provider::http::{Answer, Means, Reason};
use serde::de::{self, DeserializeOwned};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::error::{Error, Result};

/// A service account's key, in the JSON that Google writes.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Key {
    pub(crate) client_email: String,
    pub(crate) private_key: String,
    pub(crate) token_uri: String,
}

#[derive(Deserialize)]
pub(crate) struct Token {
    pub(crate) access_token: String,
    /// In seconds.
    pub(crate) expires_in: u64,
}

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

#[derive(Debug, Deserialize)]
struct ApiError {
    message: String,
    status: Option<String>,
    #[serde(default)]
    errors: Vec<ErrorReason>,
}

#[derive(Debug, Deserialize)]
struct ErrorReason {
    reason: Option<String>,
}

/// The canonical statuses with which Google refuses a request and says to retry it later.
const REFUSED_STATUSES: [&str; 2] = ["RESOURCE_EXHAUSTED", "UNAVAILABLE"];

/// Those reasons with which it does. These are its rate limits, which may have the status 403.
const REFUSED_REASONS: [&str; 2] = ["rateLimitExceeded", "userRateLimitExceeded"];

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
                Some(description) if description.contains("reasonable timeframe") => {
                    format!("this host's clock may be wrong: {error}: {description}")
                }
                Some(description) => format!("{error}: {description}"),
                None => error,
            },
            means: Means::Failed,
        },
    })
}

/// A page of one of Google's lists. The items of pools and of their providers are named for them.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Page<I> {
    #[serde(
        default,
        alias = "workloadIdentityPools",
        alias = "workloadIdentityPoolProviders"
    )]
    items: I,
    pub(crate) next_page_token: Option<String>,
    warning: Option<Warning>,
    /// The scopes that the list lacks.
    #[serde(default)]
    unreachables: Vec<String>,
}

impl<I: Items> Page<I> {
    /// Returns the items, or [`Error::Unlisted`] if the page lacks some that the project may have, so that
    /// none is taken for absent.
    pub(crate) fn into_items(self) -> Result<Vec<I::Item>> {
        if let Some(scope) = self.unreachables.into_iter().next() {
            let why = "it is unreachable".to_owned();
            return Err(Error::Unlisted { scope, why });
        }
        whole("the project", self.warning)?;
        self.items.into_items()
    }
}

/// Compute Engine's warning about a list, or about one scope of an aggregated list.
#[derive(Debug, Deserialize)]
struct Warning {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

/// The code of the warning that a list or a scope is empty, as most scopes are.
const EMPTY: &str = "NO_RESULTS_ON_PAGE";

/// Returns an error if `warning`, about the list of `scope`, says anything but that it is empty.
fn whole(scope: &str, warning: Option<Warning>) -> Result<()> {
    match warning {
        Some(Warning { code, message }) if code != EMPTY => Err(Error::Unlisted {
            scope: scope.to_owned(),
            why: format!("{code}: {message}"),
        }),
        _ => Ok(()),
    }
}

pub(crate) trait Items: Default + DeserializeOwned {
    type Item;

    fn into_items(self) -> Result<Vec<Self::Item>>;
}

impl<T: DeserializeOwned> Items for Vec<T> {
    type Item = T;

    fn into_items(self) -> Result<Vec<T>> {
        Ok(self)
    }
}

/// The items of a page of an aggregated list, by scope: a zone or a region.
pub(crate) type Aggregated<T> = BTreeMap<String, Scope<T>>;

impl<T: DeserializeOwned> Items for Aggregated<T> {
    type Item = T;

    fn into_items(self) -> Result<Vec<T>> {
        let mut all = Vec::new();
        for (name, Scope { items, warning }) in self {
            whole(&name, warning)?;
            all.extend(items);
        }
        Ok(all)
    }
}

/// The items of one scope, under the name of their collection, or a `warning` that says why there are none.
#[derive(Debug)]
pub(crate) struct Scope<T> {
    items: Vec<T>,
    warning: Option<Warning>,
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Scope<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Scope<T>, D::Error> {
        struct Fields<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Fields<T> {
            type Value = Scope<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the object of a scope of an aggregated list")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut fields: A) -> Result<Scope<T>, A::Error> {
                let (mut items, mut warning) = (Vec::new(), None);
                while let Some(field) = fields.next_key::<String>()? {
                    if field == "warning" {
                        warning = fields.next_value()?;
                    } else {
                        items.extend(fields.next_value::<Vec<T>>()?);
                    }
                }
                Ok(Scope { items, warning })
            }
        }

        deserializer.deserialize_map(Fields(PhantomData))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Operation {
    pub(crate) status: String,
    pub(crate) self_link: String,
    pub(crate) error: Option<OperationErrors>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OperationErrors {
    pub(crate) errors: Vec<OperationError>,
}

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

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Status {
    pub(crate) message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Instance {
    pub(crate) name: String,
    /// A link, as is the machine type.
    pub(crate) zone: String,
    pub(crate) machine_type: String,
    #[serde(default)]
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) disks: Vec<AttachedDisk>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachedDisk {
    #[serde(default)]
    pub(crate) boot: bool,
    /// In GiB, as a decimal string.
    pub(crate) disk_size_gb: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Address {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    /// The IP address, once it is reserved.
    pub(crate) address: Option<String>,
    /// A link, or `None` for a global address.
    pub(crate) region: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Image {
    pub(crate) name: String,
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Firewall {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) allowed: Vec<Allowed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Allowed {
    #[serde(rename = "IPProtocol")]
    pub(crate) protocol: String,
    #[serde(default)]
    pub(crate) ports: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Network {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bucket {
    pub(crate) name: String,
    pub(crate) location: String,
    pub(crate) storage_class: String,
    #[serde(default)]
    pub(crate) labels: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) soft_delete_policy: Value,
    #[serde(default)]
    pub(crate) lifecycle: Value,
}

/// A managed folder of a bucket.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Folder {
    pub(crate) name: String,
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use serde_json::json;

    use super::*;

    #[test]
    fn a_list_that_lacks_a_zone_is_no_answer() {
        let listed = |answer| {
            let page: Page<Aggregated<Network>> = serde_json::from_value(answer).expect("a page");
            Ok::<_, Error>(page.into_items()?.len())
        };
        let answer = |code: &str| {
            json!({ "items": {
                "zones/europe-west1-b": { "warning": { "code": code, "message": "none" } },
                "zones/us-central1-a": { "networks": [{ "name": "test" }] },
            } })
        };
        assert_matches!(listed(answer("NO_RESULTS_ON_PAGE")), Ok(1));
        let error = listed(answer("UNREACHABLE"));
        assert_matches!(error, Err(Error::Unlisted { scope, .. }) if scope == "zones/europe-west1-b");
        let without = json!({ "items": {}, "unreachables": ["zones/europe-west1-b"] });
        assert_matches!(listed(without), Err(Error::Unlisted { .. }));
    }
}
