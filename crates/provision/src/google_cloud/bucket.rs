//! The bucket of a project's store hosts: the bucket `<project>-<locket>` that backs the blob
//! store of every store host of the locket in the project, and the service account
//! `<locket>-store` its instances run as, the one member of the bucket's role [`ROLE`].
//!
//! The service account is marked as the locket's by its description; one without the mark, or of
//! another locket of the chain, is left, so the account `deploy` runs as and the project's own
//! are never listed. The bucket is marked by its label `locket-cluster`, as a staging bucket is,
//! without a host's; it is created in the region of the project's first store host, which it
//! keeps, with uniform bucket-level access, public access prevented, soft delete of
//! [`RETENTION`], and a lifecycle rule that aborts a multipart upload left incomplete for a day.
//! `deploy` never removes it: the project's read lists it only when the locket declares it, and
//! notes it otherwise.

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::google;
use crate::http::{self, Answer, Api, Call, Failure};
use crate::kind::{Info, Step};
use crate::mark;
use crate::plan::{Fields, Listed, Note};
use crate::resource::Kind as ResourceKind;

use super::staging::Storage;
use super::undeclared::Bucket;
use super::{Client, Kind, Locket};

/// What the plan knows of the locket's service account in a project.
pub(super) const ACCOUNT: Info = Info::new(Step::ServiceAccount);

/// What the plan knows of the locket's bucket in a project: changed in place, and never
/// replaced or removed.
pub(super) const BUCKET: Info = Info::new(Step::Bucket);

/// The bucket's fields: its location, which only its creation reads, its soft delete's
/// retention in seconds, and the members of [`ROLE`].
pub(super) const LOCATION: &str = "location";
pub(super) const SOFT_DELETE: &str = "softDelete";
pub(super) const MEMBERS: &str = "members";

/// How long Cloud Storage keeps an object deleted from the bucket, or the bucket, restorable: 90
/// days, the longest it takes. Nothing deletes from the bucket in its use, so the retention
/// costs only after a mistake, and the longest gives the most time to notice it.
pub(super) const RETENTION: u64 = 90 * 24 * 60 * 60;

/// The role on the bucket its service account holds: reading, writing, listing and deleting
/// its objects, and nothing of the bucket's own settings.
const ROLE: &str = "roles/storage.objectUser";

/// The scope of an instance's service account's tokens: Cloud Storage, read and write.
pub(super) const SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_write";

/// The longest account id of a service account IAM takes: `accountId` of
/// `projects.serviceAccounts.create` is 6 to 30 characters, and `<locket>-store` is never under 6.
const LONGEST_ACCOUNT: usize = 30;

/// IAM's API: an error answer's message is Google's ([`google::message`]).
struct Iam;

impl Api for Iam {
    fn message(body: &[u8]) -> Option<String> {
        google::message(body)
    }
}

impl Locket {
    /// Returns the account id of the service account its store hosts run as: `<locket>-store`.
    fn account(&self) -> String {
        format!("{}-store", self.name)
    }

    /// Returns the email of the service account its store hosts in `project` run as.
    pub(super) fn email(&self, project: &str) -> String {
        format!("{}@{project}.iam.gserviceaccount.com", self.account())
    }

    /// Returns why IAM would refuse the account id of the locket's service account: one longer
    /// than 30 characters.
    pub(super) fn refused_account(&self) -> Option<String> {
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

impl Answer for Binding {}

impl Client<'_> {
    /// Returns `path` of IAM's API.
    fn iam(&self, path: &str) -> String {
        format!("{}{path}", self.iam)
    }

    /// Returns the locket's service account of the project, when it holds it.
    pub(super) async fn service_account(&self) -> Call<Option<Listed>> {
        let url = self.iam(&format!("v1/projects/{}/serviceAccounts", self.project));
        let request = self.authorized(self.http.get(url)).await?;
        let (accounts, _): (Vec<Account>, _) = google::list::<Iam, _>(request).await?;
        let email = self.locket.email(&self.project);
        let ours = accounts.into_iter().find(|account| {
            account.email == email && self.locket.owns(account.description.as_deref())
        });
        Ok(ours.map(|account| Listed {
            kind: ResourceKind::GoogleCloud(Kind::ServiceAccount),
            id: account.email,
            fields: Fields::new(),
        }))
    }

    /// Creates the locket's service account, marked as the locket's.
    pub(super) async fn create_service_account(&self) -> Call<Listed> {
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
        Ok(Listed {
            kind: ResourceKind::GoogleCloud(Kind::ServiceAccount),
            id: self.locket.email(&self.project),
            fields: Fields::new(),
        })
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

    /// Returns the locket's bucket among `buckets`, the project's, when the project holds it:
    /// listed with the members of its [`ROLE`] when `declared`, and otherwise a note, so no plan
    /// removes it.
    pub(super) async fn bucket(
        &self,
        buckets: &[Bucket],
        declared: bool,
    ) -> Call<(Option<Listed>, Option<Note>)> {
        let name = super::bucket(&self.project, &self.locket.name);
        let bucket = buckets
            .iter()
            .find(|bucket| bucket.name == name && self.locket.labels(&bucket.labels));
        match bucket {
            Some(bucket) if declared => Ok((Some(self.bucket_listed(bucket).await?), None)),
            Some(bucket) => {
                let text = format!(
                    "project `{}` holds bucket `{}`, which deploy never removes",
                    self.project, bucket.name
                );
                Ok((None, Some(Note { kind: None, text })))
            }
            None => Ok((None, None)),
        }
    }

    /// Returns `bucket`, the locket's, as the plan holds it: its location, its soft
    /// delete's retention in seconds, null for none, and the members of its [`ROLE`].
    async fn bucket_listed(&self, bucket: &Bucket) -> Call<Listed> {
        let retention = bucket.soft_delete.as_ref().and_then(|policy| {
            let seconds = policy.retention.parse::<u64>().ok();
            seconds.filter(|seconds| *seconds > 0)
        });
        Ok(Listed {
            kind: ResourceKind::GoogleCloud(Kind::Bucket),
            id: bucket.name.clone(),
            fields: Fields::from([
                (String::from(LOCATION), Json::from(bucket.location.clone())),
                (String::from(SOFT_DELETE), Json::from(retention)),
                (
                    String::from(MEMBERS),
                    Json::from(self.members(&bucket.name).await?),
                ),
            ]),
        })
    }

    /// Returns the members of [`ROLE`] on the bucket `name`, sorted.
    async fn members(&self, name: &str) -> Call<Vec<String>> {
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

    /// Creates the locket's bucket in the project at the location `fields` states, with their
    /// soft delete, marked as the locket's, and sets the members of its [`ROLE`].
    pub(super) async fn create_bucket(&self, fields: &Fields<Json>) -> Call<Listed> {
        let name = super::bucket(&self.project, &self.locket.name);
        let location = fields
            .get(LOCATION)
            .and_then(Json::as_str)
            .ok_or_else(|| Failure::Refused(format!("`{LOCATION}` of bucket `{name}` missing")))?;
        let body = json!({
            "name": name,
            "location": location,
            "labels": { mark::LABEL: self.locket.id },
            "storageClass": "STANDARD",
            "iamConfiguration": {
                "uniformBucketLevelAccess": { "enabled": true },
                "publicAccessPrevention": "enforced",
            },
            "softDeletePolicy": soft_delete(fields),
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
        self.set_members(&name, fields).await?;
        self.read_bucket(&name).await
    }

    /// Sets the bucket `name` to the fields of `fields` that differ: its soft delete, and the
    /// members of its [`ROLE`].
    pub(super) async fn update_bucket(&self, name: &str, fields: &Fields<Json>) -> Call<Listed> {
        if fields.contains_key(SOFT_DELETE) {
            let body = json!({ "softDeletePolicy": soft_delete(fields) });
            let url = self.url(&format!("storage/v1/b/{name}"));
            self.storage(self.http.patch(url).json(&body)).await?;
        }
        if fields.contains_key(MEMBERS) {
            self.set_members(name, fields).await?;
        }
        self.read_bucket(name).await
    }

    /// Returns the bucket `name` as the plan holds it.
    async fn read_bucket(&self, name: &str) -> Call<Listed> {
        let request = self.http.get(self.url(&format!("storage/v1/b/{name}")));
        let request = self.authorized(request).await?;
        let (bucket, _): (Bucket, _) = http::call::<Storage, _>(request).await?;
        self.bucket_listed(&bucket).await
    }

    /// Sets the members of [`ROLE`] on the bucket `name` to those `fields` state, keeping its
    /// policy's other bindings.
    async fn set_members(&self, name: &str, fields: &Fields<Json>) -> Call<()> {
        let members = fields.get(MEMBERS).cloned().unwrap_or_else(|| json!([]));
        let url = self.url(&format!("storage/v1/b/{name}/iam"));
        let mut policy = self.storage(self.http.get(&url)).await?;
        let bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
        let mut bindings: Vec<Json> = bindings
            .into_iter()
            .filter(|binding| binding["role"] != ROLE)
            .collect();
        if members
            .as_array()
            .is_some_and(|members| !members.is_empty())
        {
            bindings.push(json!({ "role": ROLE, "members": members }));
        }
        policy["bindings"] = Json::from(bindings);
        let emails: Vec<String> = members
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|member| member.as_str()?.strip_prefix("serviceAccount:"))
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

/// Returns whether `failure` says one of the service accounts `emails` does not exist: IAM
/// answers so for a service account made seconds before, which the other Google APIs do not yet
/// show. Only an account the same change names counts.
pub(super) fn unseen_account(failure: &Failure, emails: &[String]) -> bool {
    matches!(failure, Failure::Refused(message)
        if message.contains("does not exist")
            && emails.iter().any(|email| message.contains(email.as_str())))
}

/// Returns the soft delete policy of `fields`, as Cloud Storage takes it: the retention in
/// seconds, as text, `0` for none.
fn soft_delete(fields: &Fields<Json>) -> Json {
    let seconds = fields.get(SOFT_DELETE).and_then(Json::as_u64).unwrap_or(0);
    json!({ "retentionDurationSeconds": seconds.to_string() })
}
