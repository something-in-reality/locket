//! The bucket of a project's store hosts: the bucket `<project>-<locket>` that backs the blob
//! store of every store host of the locket in the project, and the service account
//! `<locket>-store` its instances run as, the one member of the bucket's role
//! ([`ROLE`](super::buckets::ROLE)).
//!
//! The service account is marked as the locket's by its description; one without the mark, or of
//! another locket of the chain, is left, so the account `deploy` runs as and the project's own
//! are never listed. The bucket is marked by its label `locket-cluster`, as a staging bucket is,
//! without a host's; it is created in the region of the project's first store host, which it
//! keeps, with the settings of every bucket ([`buckets`](super::buckets)).
//! `deploy` never removes it: the project's read lists it only when the locket declares it, and
//! notes it otherwise.

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::google;
use crate::http::{self, Answer, Call, Failure};
use crate::kind::{Info, Step};
use crate::mark;
use crate::plan::{Fields, Listed, Note};
use crate::resource::Kind as ResourceKind;

use super::federation::Iam;
use super::undeclared::Bucket;
use super::{Client, Kind, Locket};

/// What the plan knows of the locket's service account in a project.
pub(super) const ACCOUNT: Info = Info::new(Step::ServiceAccount);

/// The scope of an instance's service account's tokens: Cloud Storage, read and write.
pub(super) const SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_write";

/// The longest account id of a service account IAM takes: `accountId` of
/// `projects.serviceAccounts.create` is 6 to 30 characters, and `<locket>-store` is never under 6.
const LONGEST_ACCOUNT: usize = 30;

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

impl Client<'_> {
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
    /// listed with the members of its role when `declared`, and otherwise a note, so no plan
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
            Some(bucket) if declared => {
                let listed = self.bucket_listed(Kind::Bucket, bucket).await?;
                Ok((Some(listed), None))
            }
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

    /// Creates the locket's bucket in the project at the location `fields` states, with their
    /// soft delete, marked as the locket's, and sets the members of its role.
    pub(super) async fn create_store_bucket(&self, fields: &Fields<Json>) -> Call<Listed> {
        let name = super::bucket(&self.project, &self.locket.name);
        let labels = json!({ mark::LABEL: self.locket.id });
        self.create_bucket(Kind::Bucket, &name, labels, fields)
            .await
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
