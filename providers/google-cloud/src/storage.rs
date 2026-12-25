//! The locket's bucket, which is private and has the label of the locket. Whom it admits is not declared: a person
//! gives the service account of its key the right to its objects, once.

use controller::{Change, Found, Resources};
use http::{Method, StatusCode};
use provider::http::json;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::State;
use crate::client::{Client, STORAGE};
use crate::error::{Error, Result};
use crate::machine::{HOST, LOCKET, Locket, Making};
use crate::wire;

/// How long a deleted object is kept.
const KEPT: u64 = 30 * 24 * 60 * 60;

/// The days after which an upload that did not end is deleted.
const UNFINISHED: u64 = 1;

/// What the locket loses with the bucket.
const LOST: &str = "the locket's use of what is in it";

const BUCKET: &str = "bucket ";

/// The settings of the bucket, of `account.nix`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// A region or a multi-region, as Cloud Storage names it.
    location: String,
    /// `STANDARD` if there is none.
    storage_class: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) name: String,
    pub(crate) settings: Settings,
}

/// Whose the bucket is, by its label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum Owner {
    #[serde(rename = "this locket")]
    Locket,
    #[serde(rename = "somebody else")]
    Other,
    #[serde(rename = "nobody (delete it to end its cost)")]
    Nobody,
}

/// Where and how Cloud Storage keeps the bucket, its location and class in upper case as it writes both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Stored {
    owner: Owner,
    location: String,
    storage_class: String,
    /// How long a deleted object is kept, in seconds.
    kept: u64,
    /// The days after which an upload that did not end is deleted.
    unfinished: Option<u64>,
}

impl From<&Settings> for Stored {
    fn from(settings: &Settings) -> Stored {
        let class = settings.storage_class.as_deref().unwrap_or("STANDARD");
        Stored {
            owner: Owner::Locket,
            location: settings.location.to_ascii_uppercase(),
            storage_class: class.to_ascii_uppercase(),
            kept: KEPT,
            unfinished: Some(UNFINISHED),
        }
    }
}

impl Stored {
    fn read(bucket: &wire::Bucket, owner: Owner) -> Stored {
        let kept = bucket.soft_delete_policy["retentionDurationSeconds"].as_str();
        let rules = bucket.lifecycle["rule"].as_array();
        let ends = |rule: &&Value| rule["action"]["type"] == "AbortIncompleteMultipartUpload";
        let ends = rules.and_then(|rules| rules.iter().find(ends));
        Stored {
            owner,
            location: bucket.location.to_ascii_uppercase(),
            storage_class: bucket.storage_class.to_ascii_uppercase(),
            kept: kept.and_then(|kept| kept.parse().ok()).unwrap_or(0),
            unfinished: ends.and_then(|rule| rule["condition"]["age"].as_u64()),
        }
    }

    /// Returns what of a bucket may change, as Cloud Storage writes it.
    fn body(&self) -> Value {
        json!({
            "storageClass": self.storage_class,
            "softDeletePolicy": { "retentionDurationSeconds": self.kept.to_string() },
            "lifecycle": { "rule": [{
                "action": { "type": "AbortIncompleteMultipartUpload" },
                "condition": { "age": self.unfinished },
            }] },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    MakeBucket {
        bucket: String,
        stored: Stored,
    },
    /// Sets all but the location.
    SetBucket {
        bucket: String,
        stored: Stored,
    },
    /// Takes the locket's label off the bucket, which stays as it is, once the locket has the bucket `next`.
    Release {
        bucket: String,
        next: Option<String>,
    },
}

/// Returns the changes that turn `found` into the bucket `wanted`. No bucket is ever deleted: one that is no
/// longer wanted is nobody's.
pub(crate) fn plan(wanted: Option<&Wanted>, found: &Resources<State>) -> Vec<Change<State, Step>> {
    let kept = wanted.and_then(|Wanted { name, settings }| {
        store(
            format!("{BUCKET}{name}"),
            name,
            &Stored::from(settings),
            found,
        )
    });
    let mut changes = Vec::from_iter(kept);
    for (resource, found) in found {
        if let (State::Bucket(stored), Some(bucket)) = (&found.state, resource.strip_prefix(BUCKET))
            && stored.owner != Owner::Nobody
            && wanted.is_none_or(|wanted| wanted.name != bucket)
        {
            let release = Step::Release {
                bucket: bucket.to_owned(),
                next: wanted.map(|wanted| wanted.name.clone()),
            };
            let stored = Stored {
                owner: Owner::Nobody,
                ..stored.clone()
            };
            changes.push(Change::to(resource, State::Bucket(stored), vec![release]).losing(LOST));
        }
    }
    changes
}

/// Returns the change that keeps `bucket`, the resource `resource`, as `wanted`.
fn store(
    resource: String,
    bucket: &str,
    wanted: &Stored,
    found: &Resources<State>,
) -> Option<Change<State, Step>> {
    let (bucket, stored) = (bucket.to_owned(), wanted.clone());
    let change = |steps| Change::to(&resource, State::Bucket(wanted.clone()), steps);
    match found.get(&resource).map(|found| &found.state) {
        Some(State::Bucket(has)) if has == wanted => None,
        Some(State::Bucket(has)) if has.location != wanted.location => {
            let why = format!("a bucket cannot leave its location, {}", has.location);
            Some(change(Vec::new()).refused(why))
        }
        Some(_) => Some(change(vec![Step::SetBucket { bucket, stored }])),
        None => Some(change(vec![Step::MakeBucket { bucket, stored }])),
    }
}

fn whose(ours: bool, state: State) -> Found<State> {
    match ours {
        true => Found::ours(state),
        false => Found::theirs(state),
    }
}

/// Returns the locket's buckets among those `listed`, and one with the name of the bucket `wanted` that is not the
/// locket's.
pub(crate) async fn buckets(
    client: &Client,
    locket: &Locket,
    wanted: Option<&Wanted>,
    listed: &[wire::Bucket],
) -> Result<Resources<State>> {
    let mut resources = Resources::new();
    if let Some(Wanted { name, .. }) = wanted
        && !listed.iter().any(|bucket| bucket.name == *name)
        && is_elsewhere(client, name).await?
    {
        resources.insert(
            format!("{BUCKET}{name}"),
            Found::theirs(State::Elsewhere {}),
        );
    }
    for bucket in listed {
        // A staging bucket has a host's label too.
        let ours = locket.labels(&bucket.labels) && !bucket.labels.contains_key(HOST);
        let named = wanted.filter(|wanted| wanted.name == bucket.name);
        if ours || named.is_some() {
            let owner = if ours { Owner::Locket } else { Owner::Other };
            let state = State::Bucket(Stored::read(bucket, owner));
            resources.insert(format!("{BUCKET}{}", bucket.name), whose(ours, state));
        }
    }
    Ok(resources)
}

/// Returns whether another project has a bucket named `bucket`, which this one lacks. Every bucket of Google's has
/// a name of its own, and one that may not be read exists.
async fn is_elsewhere(client: &Client, bucket: &str) -> Result<bool> {
    let url = format!("{STORAGE}b/{bucket}");
    match client.find::<IgnoredAny>(&url).await {
        Ok(found) => Ok(found.is_some()),
        Err(Error::Provider(provider::Error::Status {
            status: StatusCode::FORBIDDEN,
            ..
        })) => Ok(true),
        Err(error) => Err(error),
    }
}

impl Making<'_> {
    pub(crate) async fn store(&self, step: &Step) -> Result<()> {
        let client = self.client;
        let write = |method, url: String, body: Value| async move {
            client.write(self.permit, method, &url, json(&body)).await
        };
        match step {
            Step::MakeBucket { bucket, stored } => {
                let mut body = stored.body();
                body["name"] = json!(bucket);
                body["location"] = json!(stored.location);
                body["labels"] = json!({ LOCKET: self.locket.label() });
                body["iamConfiguration"] = json!({
                    "uniformBucketLevelAccess": { "enabled": true },
                    "publicAccessPrevention": "enforced",
                });
                let url = format!("{STORAGE}b?project={}", client.project());
                write(Method::POST, url, body).await
            }
            Step::SetBucket { bucket, stored } => {
                write(Method::PATCH, format!("{STORAGE}b/{bucket}"), stored.body()).await
            }
            Step::Release { bucket, next } => {
                if let Some(next) = next {
                    let has: Option<wire::Bucket> =
                        client.find(&format!("{STORAGE}b/{next}")).await?;
                    let exists = has.is_some();
                    if !has.is_some_and(|has| self.locket.labels(&has.labels)) {
                        let next = next.clone();
                        return Err(Error::Next { next, exists });
                    }
                }
                let body = json!({ "labels": { LOCKET: null } });
                write(Method::PATCH, format!("{STORAGE}b/{bucket}"), body).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use controller::test::plans_once;

    use super::*;
    use crate::GoogleCloud;

    fn wanted() -> Wanted {
        Wanted {
            name: "home".to_owned(),
            settings: Settings {
                location: "us-central1".to_owned(),
                storage_class: None,
            },
        }
    }

    /// Returns what a project has once `wanted` is made.
    fn made(wanted: &Wanted) -> Resources<State> {
        let state = State::Bucket(Stored::from(&wanted.settings));
        [(format!("bucket {}", wanted.name), Found::ours(state))].into()
    }

    /// Returns the plan that turns `found` into `wanted`.
    fn planned(wanted: Option<&Wanted>, found: &Resources<State>) -> Vec<Change<State, Step>> {
        let all = crate::Wanted {
            storage: wanted.cloned(),
            ..crate::Wanted::default()
        };
        plans_once::<GoogleCloud>(&all, found);
        plan(wanted, found)
    }

    #[test]
    fn a_bucket_is_made_and_then_changes_nothing() {
        let wanted = wanted();
        let changes = planned(Some(&wanted), &Resources::new());
        let make = Step::MakeBucket {
            bucket: "home".to_owned(),
            stored: Stored::from(&wanted.settings),
        };
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].steps.as_deref(), Ok(&[make][..]));
        assert_eq!(planned(Some(&wanted), &made(&wanted)), []);
    }

    #[test]
    fn a_bucket_changes_its_class_in_place_and_never_leaves_its_location() {
        let (mut wanted, found) = (wanted(), made(&wanted()));
        wanted.settings.storage_class = Some("nearline".to_owned());
        let changes = planned(Some(&wanted), &found);
        assert_eq!(changes.len(), 1);
        assert!(matches!(
            changes[0].steps.as_deref(),
            Ok([Step::SetBucket { .. }])
        ));
        wanted.settings.location = "us".to_owned();
        let refused = "a bucket cannot leave its location, US-CENTRAL1".to_owned();
        assert_eq!(planned(Some(&wanted), &found)[0].steps, Err(refused));
    }

    #[test]
    fn the_bucket_is_let_go_as_a_loss_where_another_is_wanted_or_none_and_nothing_is_deleted() {
        let mut other = wanted();
        other.name = "another".to_owned();
        for wanted_now in [None, Some(&other)] {
            let changes = planned(wanted_now, &made(&wanted()));
            let lost = changes.iter().filter(|change| change.loses.is_some());
            let lost: Vec<_> = lost
                .map(|change| (change.resource.as_str(), change.steps.as_deref()))
                .collect();
            let release = [Step::Release {
                bucket: "home".to_owned(),
                next: wanted_now.map(|wanted| wanted.name.clone()),
            }];
            assert_eq!(lost, [("bucket home", Ok(&release[..]))]);
            assert!(changes.iter().all(|change| change.to.is_some()));
        }
    }
}
