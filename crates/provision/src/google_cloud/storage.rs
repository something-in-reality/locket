//! The project's buckets through Cloud Storage's SDK: the bucket `<project>-<locket>` that backs
//! the blob store of the locket's store hosts in the project, whose one member of the role
//! [`ROLE`] is the service account its instances run as; the bucket
//! `<project>-<locket>-<host>-<name>` a host writes to, whose one member is its federated
//! principal ([`federation`](super::federation)); and an instance's staging bucket
//! ([`staging`](super::staging)).
//!
//! A bucket is marked by its label `locket-cluster`; a host's bucket by its host's,
//! `locket-host`, and its name's, `locket-bucket`, too. The locket's own are created with uniform
//! bucket-level access, public access prevented, soft delete, and a lifecycle rule that aborts a
//! multipart upload left incomplete for a day.
//!
//! A host's bucket holds a restic repository, as rustic writes one, with a file per snapshot
//! under `snapshots/`: a read of it reads when its newest snapshot was written.

use google_cloud_gax::paginator::ItemPaginator as _;
use google_cloud_iam_v1::model::{Binding, Policy};
use google_cloud_storage::model::Bucket;
use google_cloud_storage::model::bucket::lifecycle::Rule;
use google_cloud_storage::model::bucket::lifecycle::rule::{Action, Condition};
use google_cloud_storage::model::bucket::{
    IamConfig, Lifecycle, SoftDeletePolicy, iam_config::UniformBucketLevelAccess,
};
use google_cloud_wkt::{Duration, FieldMask};
use jiff::Timestamp;

use crate::http::{self, Call, Failure};

use super::{Client, called, unseen_account};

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

/// Returns the resource name of the bucket `name`: `projects/_/buckets/<name>`.
pub(super) fn path(name: &str) -> String {
    format!("projects/_/buckets/{name}")
}

/// Returns the name of `bucket`: the last segment of its resource name.
pub(super) fn name(bucket: &Bucket) -> &str {
    super::last(&bucket.name)
}

/// Returns how long an object deleted from `bucket` stays restorable, in seconds; `None` for no
/// soft delete.
pub(super) fn retention(bucket: &Bucket) -> Option<u64> {
    let policy = bucket.soft_delete_policy.as_ref()?;
    let seconds = policy.retention_duration.as_ref()?.seconds();
    u64::try_from(seconds).ok().filter(|seconds| *seconds > 0)
}

/// Returns the soft delete policy of `retention` seconds, `None` for none.
fn soft_delete(retention: Option<u64>) -> SoftDeletePolicy {
    let seconds = i64::try_from(retention.unwrap_or(0)).expect("a retention fits in an i64");
    SoftDeletePolicy::new().set_retention_duration(Duration::clamp(seconds, 0))
}

/// Returns a bucket of the locket's, `labels` its labels, at `location` with soft delete of
/// `retention` seconds: private, and aborting a multipart upload left incomplete for a day.
pub(super) fn private(
    labels: impl IntoIterator<Item = (&'static str, String)>,
    location: &str,
    retention: Option<u64>,
) -> Bucket {
    let abort = Rule::new()
        .set_action(Action::new().set_type("AbortIncompleteMultipartUpload"))
        .set_condition(Condition::new().set_age_days(1));
    Bucket::new()
        .set_location(location)
        .set_storage_class("STANDARD")
        .set_labels(labels)
        .set_iam_config(
            IamConfig::new()
                .set_uniform_bucket_level_access(UniformBucketLevelAccess::new().set_enabled(true))
                .set_public_access_prevention("enforced"),
        )
        .set_soft_delete_policy(soft_delete(retention))
        .set_lifecycle(Lifecycle::new().set_rule([abort]))
}

/// Returns the members of [`ROLE`] of `policy`, sorted.
fn members(policy: Policy) -> Vec<String> {
    let mut members: Vec<String> = (policy.bindings.into_iter())
        .filter(|binding| binding.role == ROLE)
        .flat_map(|binding| binding.members)
        .collect();
    members.sort();
    members
}

impl Client<'_> {
    /// Returns each bucket the project holds.
    pub(super) async fn project_buckets(&self) -> Call<Vec<Bucket>> {
        let control = &self.clients().await?.control;
        let mut items = control
            .list_buckets()
            .set_parent(format!("projects/{}", self.project))
            .by_item();
        let mut buckets = Vec::new();
        while let Some(bucket) = items.next().await {
            buckets.push(called(bucket)?);
        }
        Ok(buckets)
    }

    /// Returns each bucket the project holds, as the current observe read it.
    pub(super) async fn read_buckets(&self) -> Call<Vec<Bucket>> {
        let read = self.read();
        let buckets = read.buckets.get_or_try_init(|| self.project_buckets());
        Ok(buckets.await?.clone())
    }

    /// Creates `bucket` as `name` in the project, and returns it as the project holds it.
    pub(super) async fn create_bucket(&self, name: &str, bucket: Bucket) -> Call<Bucket> {
        let control = &self.clients().await?.control;
        let created = control
            .create_bucket()
            .set_parent("projects/_")
            .set_bucket_id(name)
            .set_bucket(bucket.set_project(format!("projects/{}", self.project)))
            .send()
            .await;
        called(created)
            .map_err(|failure| failure.context(&format!("failed to create bucket `{name}`")))
    }

    /// Sets the soft delete of the bucket `name` to `retention` seconds, `None` for none, and
    /// returns it as the project holds it.
    pub(super) async fn set_soft_delete(&self, name: &str, retention: Option<u64>) -> Call<Bucket> {
        let control = &self.clients().await?.control;
        let bucket = Bucket::new()
            .set_name(path(name))
            .set_soft_delete_policy(soft_delete(retention));
        let updated = control
            .update_bucket()
            .set_bucket(bucket)
            .set_update_mask(FieldMask::default().set_paths(["soft_delete_policy"]))
            .send()
            .await;
        called(updated)
    }

    /// Returns the members of [`ROLE`] on the bucket `name`, sorted.
    pub(super) async fn members(&self, name: &str) -> Call<Vec<String>> {
        let control = &self.clients().await?.control;
        let policy = called(
            control
                .get_iam_policy()
                .set_resource(path(name))
                .send()
                .await,
        )?;
        Ok(members(policy))
    }

    /// Sets the members of [`ROLE`] on the bucket `name` to `members`, keeping its policy's other
    /// bindings, and returns the members the policy then holds; sent again while IAM does not yet
    /// show a service account it names ([`http::settled`]).
    pub(super) async fn set_members(&self, name: &str, members: &[String]) -> Call<Vec<String>> {
        let control = &self.clients().await?.control;
        let mut policy = called(
            control
                .get_iam_policy()
                .set_resource(path(name))
                .send()
                .await,
        )?;
        policy.bindings.retain(|binding| binding.role != ROLE);
        if !members.is_empty() {
            let binding = Binding::new()
                .set_role(ROLE)
                .set_members(members.iter().cloned());
            policy.bindings.push(binding);
        }
        let emails: Vec<String> = (members.iter())
            .filter_map(|member| member.strip_prefix("serviceAccount:"))
            .map(str::to_owned)
            .collect();
        http::settled(
            |failure| unseen_account(failure, &emails),
            || async {
                let set = control
                    .set_iam_policy()
                    .set_resource(path(name))
                    .set_policy(policy.clone())
                    .send()
                    .await;
                called(set)
            },
        )
        .await
        .map(self::members)
    }

    /// Returns when the newest snapshot of the bucket `name` was written, when it holds one.
    pub(super) async fn newest(&self, name: &str) -> Call<Option<Timestamp>> {
        let control = &self.clients().await?.control;
        let mut objects = control
            .list_objects()
            .set_parent(path(name))
            .set_prefix(SNAPSHOTS)
            .by_item();
        let mut newest = None;
        while let Some(object) = objects.next().await {
            let created = called(object)?.create_time.map(|time| {
                Timestamp::new(time.seconds(), time.nanos()).unwrap_or(Timestamp::UNIX_EPOCH)
            });
            newest = newest.max(created);
        }
        Ok(newest)
    }

    /// Deletes each version of each object of the bucket `name`, then the bucket.
    pub(super) async fn delete_bucket(&self, name: &str) -> Call<()> {
        let control = &self.clients().await?.control;
        let mut objects = control
            .list_objects()
            .set_parent(path(name))
            .set_versions(true)
            .by_item();
        while let Some(object) = objects.next().await {
            let object = called(object)?;
            let deleted = control
                .delete_object()
                .set_bucket(path(name))
                .set_object(object.name)
                .set_generation(object.generation)
                .send()
                .await;
            match called(deleted) {
                Ok(()) | Err(Failure::Absent(_)) => {}
                Err(failure) => return Err(failure),
            }
        }
        called(control.delete_bucket().set_name(path(name)).send().await)
    }
}
