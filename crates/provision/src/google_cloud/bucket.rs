//! The project's buckets and the store hosts' service account: the bucket `<project>-<locket>`
//! that backs the blob store of the locket's store hosts in the project, the service account
//! `<locket>-store` its instances run as, the one member of the bucket's role [`ROLE`], and the
//! bucket `<project>-<locket>-<host>-<name>` a host writes to, whose one member is its federated
//! principal ([`federation`](super::federation)).
//!
//! The service account is marked as the locket's by its description. A bucket is marked by its
//! label `locket-cluster`, as a staging bucket is; a host's bucket by its host's, `locket-host`,
//! and its name's, `locket-bucket`, too. Each is created with uniform bucket-level access, public
//! access prevented, soft delete, and a lifecycle rule that aborts a multipart upload left
//! incomplete for a day.
//!
//! A host's bucket holds a restic repository, as rustic writes one, with a file per snapshot
//! under `snapshots/`: a read of it reads when its newest snapshot was written.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::google;
use crate::http::{self, Answer, Call, Failure};
use crate::mark;

use super::federation::Iam;
use super::staging::Storage;
use super::{Client, Locket};

/// How long Cloud Storage keeps an object deleted from a bucket, or the bucket, restorable: 90
/// days, the longest it takes, which gives the most time to notice a mistake and keeps what a
/// host's own pruning deletes.
pub(super) const RETENTION: u64 = 90 * 24 * 60 * 60;

/// The role on a bucket its one member holds: reading, writing, listing and deleting its
/// objects, and nothing of the bucket's own settings.
const ROLE: &str = "roles/storage.objectUser";

/// The prefix of a restic repository's snapshot files.
const SNAPSHOTS: &str = "snapshots/";

/// The scope of an instance's service account's tokens: Cloud Storage, read and write.
pub(super) const SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_write";

/// The longest account id of a service account IAM takes: `accountId` of
/// `projects.serviceAccounts.create` is 6 to 30 characters, and `<locket>-store` is never under 6.
const LONGEST_ACCOUNT: usize = 30;

impl Locket {
    /// Returns the account id of the service account its store hosts run as: `<locket>-store`.
    pub(super) fn account(&self) -> String {
        format!("{}-store", self.name)
    }

    /// Returns the email of the service account its store hosts in `project` run as.
    #[must_use]
    pub fn email(&self, project: &str) -> String {
        format!("{}@{project}.iam.gserviceaccount.com", self.account())
    }

    /// Returns why IAM would refuse the account id of the locket's service account: one longer
    /// than 30 characters.
    #[must_use]
    pub fn refused_account(&self) -> Option<String> {
        let account = self.account();
        (account.len() > LONGEST_ACCOUNT).then(|| {
            format!(
                "invalid locket `{}` of store hosts in Google Cloud: its service account \
                 `{account}` is longer than {LONGEST_ACCOUNT} characters",
                self.name
            )
        })
    }
}

/// A service account of the project as IAM lists it.
#[derive(Debug, Deserialize)]
struct Account {
    email: String,
    #[serde(default)]
    description: Option<String>,
}

impl Answer for Account {
    const IGNORED: &'static [&'static str] = &[
        "name",
        "projectId",
        "uniqueId",
        "displayName",
        "etag",
        "oauth2ClientId",
        "disabled",
    ];
}

/// A bucket's IAM policy, as Cloud Storage answers it and takes it.
#[derive(Debug, Deserialize)]
struct Policy {
    #[serde(default)]
    bindings: Vec<Binding>,
}

impl Answer for Policy {
    const IGNORED: &'static [&'static str] = &["kind", "resourceId", "version", "etag"];
}

/// A binding of a bucket's IAM policy: a role and its members.
#[derive(Debug, Deserialize)]
struct Binding {
    role: String,
    #[serde(default)]
    members: Vec<String>,
}

impl Answer for Binding {
    const IGNORED: &'static [&'static str] = &["condition"];
}

/// An object of a bucket as a list of it answers, with only its creation time.
#[derive(Debug, Deserialize)]
struct Created {
    #[serde(rename = "timeCreated")]
    created: Timestamp,
}

impl Answer for Created {}

/// Returns whether `failure` says one of the service accounts `emails` does not exist: IAM
/// answers so for a service account made seconds before, which the other Google APIs do not yet
/// show. Only an account the same change names counts.
pub(super) fn unseen_account(failure: &Failure, emails: &[String]) -> bool {
    matches!(failure, Failure::Refused(message)
        if message.contains("does not exist")
            && emails.iter().any(|email| message.contains(email.as_str())))
}

/// A bucket of the project, by its name, with its labels, location and soft delete policy.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Bucket {
    /// Its name.
    pub(super) name: String,
    /// Its labels.
    #[serde(default)]
    pub(super) labels: BTreeMap<String, String>,
    /// Its location, as `US-CENTRAL1`.
    #[serde(default)]
    pub(super) location: String,
    /// Its soft delete policy.
    #[serde(default, rename = "softDeletePolicy")]
    soft_delete: Option<SoftDelete>,
}

impl Bucket {
    /// Returns how long an object deleted from it stays restorable, in seconds; `None` for no
    /// soft delete.
    pub(super) fn retention(&self) -> Option<u64> {
        let policy = self.soft_delete.as_ref()?;
        policy.retention.parse().ok().filter(|seconds| *seconds > 0)
    }
}

/// A bucket's soft delete policy: how long a deleted object stays restorable, in seconds as
/// text, `0` for none.
#[derive(Debug, Clone, Deserialize)]
struct SoftDelete {
    /// The retention.
    #[serde(rename = "retentionDurationSeconds")]
    retention: String,
}

impl Answer for Bucket {}

/// Returns the soft delete policy of `retention` seconds, `None` for none, as Cloud Storage takes
/// it.
fn soft_delete(retention: Option<u64>) -> Json {
    json!({ "retentionDurationSeconds": retention.unwrap_or(0).to_string() })
}

impl Client<'_> {
    /// Returns the email of the locket's service account, when the project holds it marked the
    /// locket's.
    pub(super) async fn service_account(&self) -> Call<Option<String>> {
        let url = self.iam(&format!("v1/projects/{}/serviceAccounts", self.project));
        let request = self.authorized(self.http.get(url)).await?;
        let (accounts, _): (Vec<Account>, _) = google::list::<Iam, _>(request).await?;
        let email = self.locket.email(&self.project);
        let ours = accounts.into_iter().find(|account| {
            account.email == email && self.locket.owns(account.description.as_deref())
        });
        Ok(ours.map(|account| account.email))
    }

    /// Creates the locket's service account, marked the locket's, and returns its email.
    pub(super) async fn insert_service_account(&self) -> Call<String> {
        let url = self.iam(&format!("v1/projects/{}/serviceAccounts", self.project));
        let body = json!({
            "accountId": self.locket.account(),
            "serviceAccount": {
                "displayName": self.locket.account(),
                "description": self.locket.mark(),
            },
        });
        let request = self.authorized(self.http.post(url).json(&body)).await?;
        http::call::<Iam, Json>(request).await?;
        Ok(self.locket.email(&self.project))
    }

    /// Deletes the service account `email`.
    pub(super) async fn delete_service_account(&self, email: &str) -> Call<()> {
        let url = self.iam(&format!(
            "v1/projects/{}/serviceAccounts/{email}",
            self.project
        ));
        let request = self.authorized(self.http.delete(url)).await?;
        http::call::<Iam, Json>(request).await.map(drop)
    }

    /// Returns the members of [`ROLE`] on the bucket `name`, sorted.
    pub(super) async fn members(&self, name: &str) -> Call<Vec<String>> {
        let request = self.http.get(self.url(&format!("storage/v1/b/{name}/iam")));
        let request = self.authorized(request).await?;
        let (policy, _): (Policy, _) = http::call::<Storage, _>(request).await?;
        let mut members: Vec<String> = policy
            .bindings
            .into_iter()
            .filter(|binding| binding.role == ROLE)
            .flat_map(|binding| binding.members)
            .collect();
        members.sort();
        Ok(members)
    }

    /// Returns when the newest snapshot of the bucket `name` was written, when it holds one.
    pub(super) async fn newest(&self, name: &str) -> Call<Option<Timestamp>> {
        let query = [
            ("prefix", SNAPSHOTS),
            ("fields", "items(timeCreated),nextPageToken"),
        ];
        let request = self.http.get(self.url(&format!("storage/v1/b/{name}/o")));
        let request = self.authorized(request.query(&query)).await?;
        let (objects, _): (Vec<Created>, _) = google::list::<Storage, _>(request).await?;
        Ok(objects.into_iter().map(|object| object.created).max())
    }

    /// Creates the locket's bucket `name` at `location`, with soft delete of `retention` seconds,
    /// marked the locket's and, for a host's bucket, `host`'s as its bucket `(host, bucket)`,
    /// sets `members` as the members of its [`ROLE`], and returns it as the project holds it.
    pub(super) async fn insert_bucket(
        &self,
        name: &str,
        host: Option<(&str, &str)>,
        location: &str,
        retention: Option<u64>,
        members: &[String],
    ) -> Call<Bucket> {
        let mut labels = json!({ mark::LABEL: self.locket.id });
        if let Some((host, bucket)) = host {
            labels[super::HOST_LABEL] = Json::from(host);
            labels[super::BUCKET_LABEL] = Json::from(bucket);
        }
        let body = json!({
            "name": name,
            "location": location,
            "labels": labels,
            "storageClass": "STANDARD",
            "iamConfiguration": {
                "uniformBucketLevelAccess": { "enabled": true },
                "publicAccessPrevention": "enforced",
            },
            "softDeletePolicy": soft_delete(retention),
            "lifecycle": { "rule": [{
                "action": { "type": "AbortIncompleteMultipartUpload" },
                "condition": { "age": 1 },
            }] },
        });
        let request = self
            .http
            .post(self.url("storage/v1/b"))
            .query(&[("project", &self.project)])
            .json(&body);
        self.storage(request)
            .await
            .map_err(|failure| failure.context(&format!("failed to create bucket `{name}`")))?;
        self.set_members(name, members).await?;
        self.get_bucket(name).await
    }

    /// Sets the soft delete of the bucket `name` to `retention` seconds, `None` for none.
    pub(super) async fn patch_soft_delete(&self, name: &str, retention: Option<u64>) -> Call<()> {
        let body = json!({ "softDeletePolicy": soft_delete(retention) });
        let url = self.url(&format!("storage/v1/b/{name}"));
        self.storage(self.http.patch(url).json(&body))
            .await
            .map(drop)
    }

    /// Returns the bucket `name` as the project holds it.
    pub(super) async fn get_bucket(&self, name: &str) -> Call<Bucket> {
        let request = self.http.get(self.url(&format!("storage/v1/b/{name}")));
        let request = self.authorized(request).await?;
        let (bucket, _): (Bucket, _) = http::call::<Storage, _>(request).await?;
        Ok(bucket)
    }

    /// Sets the members of [`ROLE`] on the bucket `name` to `members`, keeping its policy's other
    /// bindings; sent again while IAM does not yet show a service account it names
    /// ([`http::settled`]).
    pub(super) async fn set_members(&self, name: &str, members: &[String]) -> Call<()> {
        let url = self.url(&format!("storage/v1/b/{name}/iam"));
        let mut policy = self.storage(self.http.get(&url)).await?;
        let bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
        let mut bindings: Vec<Json> = bindings
            .into_iter()
            .filter(|binding| binding["role"] != ROLE)
            .collect();
        if !members.is_empty() {
            bindings.push(json!({ "role": ROLE, "members": members }));
        }
        policy["bindings"] = Json::from(bindings);
        let emails: Vec<String> = (members.iter())
            .filter_map(|member| member.strip_prefix("serviceAccount:"))
            .map(str::to_owned)
            .collect();
        http::settled(
            |failure| unseen_account(failure, &emails),
            || self.storage(self.http.put(&url).json(&policy)),
        )
        .await
        .map(drop)
    }
}
