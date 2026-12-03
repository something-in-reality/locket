//! The buckets a host writes to, each `locket.buckets.<name>` of the host ([`Bucket`]): in the
//! project the bucket names, the bucket `<project>-<locket>-<host>-<name>`, whose role [`ROLE`]
//! one member holds, the federated principal of the subject `<host>-<name>` of the locket's pool,
//! which the bucket's own provider admits a token of ([`federation`](super::federation)). What
//! signs with the host's key of the bucket's name writes to that bucket alone.
//!
//! The settings and the role below are every bucket's, the bucket of store hosts'
//! ([`bucket`](super::bucket)) as well.
//!
//! A bucket is marked by its labels: `locket-cluster`, the locket's id, `locket-host`, its host,
//! and `locket-bucket`, its name. It is created in its host's region when the host is a cloud
//! host of the project, and otherwise in the region of the project's first cloud host, and keeps
//! that location; with uniform bucket-level access, public access prevented, soft delete of
//! [`RETENTION`], and a lifecycle rule that aborts a multipart upload left incomplete for a day.
//! `deploy` never removes a bucket: a read lists it only while a host states it, and notes it
//! otherwise. A read fails each bucket while the project's number, as the pool's name holds it,
//! is not the one its account file states.
//!
//! A read checks each stated bucket the project holds for its newest snapshot, the newest object
//! under `snapshots/`, where a restic repository, as rustic writes one, holds a file per
//! snapshot: it notes a bucket that holds none, and one whose newest is older than twice the
//! host's `every`.

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Span, SpanRelativeTo, SpanRound, Timestamp, Unit};
use p256::ecdsa::VerifyingKey;
use serde::{Deserialize, Deserializer};
use serde_json::{Value as Json, json};

use crate::Error;
use crate::google;
use crate::http::{self, Answer, Call, Failure};
use crate::kind::{Info, Step};
use crate::mark;
use crate::plan::{Fields, Listed, Note};
use crate::resource::Kind as ResourceKind;

use super::bucket::unseen_account;
use super::federation::{self, CONDITION, DISABLED, ISSUER_URI, JWKS};
use super::staging::Storage;
use super::undeclared::Bucket as Held;
use super::{Client, HOST_LABEL, Host, Kind, LONGEST, Locket};

/// What the plan knows of a bucket: changed in place, and never replaced or removed.
pub(super) const BUCKET: Info = Info::new(Step::Bucket);

/// A bucket's fields: its location, which only its creation reads, its soft delete's retention
/// in seconds, and the members of [`ROLE`].
pub(super) const LOCATION: &str = "location";
pub(super) const SOFT_DELETE: &str = "softDelete";
pub(super) const MEMBERS: &str = "members";

/// How long Cloud Storage keeps an object deleted from a bucket, or the bucket, restorable: 90
/// days, the longest it takes, which gives the most time to notice a mistake and keeps what a
/// host's own pruning deletes.
pub(super) const RETENTION: u64 = 90 * 24 * 60 * 60;

/// The role on a bucket its one member holds: reading, writing, listing and deleting its
/// objects, and nothing of the bucket's own settings.
pub(super) const ROLE: &str = "roles/storage.objectUser";

/// The label of a host's bucket naming the bucket, beside the locket's ([`mark::LABEL`]) and
/// the host's ([`HOST_LABEL`]).
pub(super) const BUCKET_LABEL: &str = "locket-bucket";

/// The prefix of a restic repository's snapshot files.
const SNAPSHOTS: &str = "snapshots/";

/// A bucket a host writes to, `locket.buckets.<name>`: the project that holds it, and how often
/// the host writes a snapshot to it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// The project that holds it, declared as `accounts/google-cloud/<project>.toml`.
    pub project: String,
    /// How often the host writes a snapshot, a positive span in jiff's friendly format, days of
    /// 24 hours, as `1d`.
    #[serde(deserialize_with = "interval")]
    pub every: SignedDuration,
}

/// Reads a positive span in jiff's friendly format, days of 24 hours.
fn interval<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SignedDuration, D::Error> {
    use serde::de::Error as _;
    let text = String::deserialize(deserializer)?;
    let invalid =
        |why: &dyn std::fmt::Display| D::Error::custom(format!("invalid interval `{text}`: {why}"));
    let span: Span = text.parse().map_err(|error| invalid(&error))?;
    let every = span
        .to_duration(SpanRelativeTo::days_are_24_hours())
        .map_err(|error| invalid(&error))?;
    if every.is_positive() {
        Ok(every)
    } else {
        Err(invalid(&"not positive"))
    }
}

/// Returns `duration` in jiff's friendly format, in days of 24 hours down to minutes.
fn friendly(duration: SignedDuration) -> String {
    let round = SpanRound::new()
        .largest(Unit::Day)
        .smallest(Unit::Minute)
        .days_are_24_hours();
    match Span::try_from(duration).and_then(|span| span.round(round)) {
        Ok(span) => format!("{span:#}"),
        Err(_) => format!("{duration:#}"),
    }
}

impl Locket {
    /// Returns the name of `host`'s bucket `name` in `project`:
    /// `<project>-<locket>-<host>-<name>`.
    pub(super) fn stored(&self, project: &str, host: &str, name: &str) -> String {
        format!("{}-{name}", self.bucket(project, host))
    }
}

/// Returns the subject of `host`'s bucket `name`, and the id of its provider: `<host>-<name>`.
pub(super) fn subject(host: &str, name: &str) -> String {
    format!("{host}-{name}")
}

/// Returns the resources of the buckets `stated` in `project`, numbered `number`, each by its
/// host and name with the public key of the host's key of its name, with their
/// fields: the locket's pool, when one is stated, and each bucket and its provider. `hosts` are
/// the locket's cloud hosts in the project.
///
/// # Errors
///
/// [`Error::Declared`] when the project holds no cloud host to place a bucket of a host outside
/// it, or a bucket's name is longer than 63 characters, the name of a cloud host's staging
/// bucket or of another bucket, or its provider's id or the pool's is one IAM refuses.
pub(crate) fn resources<'a>(
    locket: &Locket,
    project: &str,
    number: u64,
    hosts: &[Host],
    stated: impl IntoIterator<Item = (&'a str, &'a str, &'a VerifyingKey)>,
) -> crate::Result<Vec<(Kind, Fields<Json>)>> {
    let fields = |value: Json| -> Fields<Json> {
        serde_json::from_value(value).expect("an object's fields")
    };
    let mut names: BTreeSet<String> = hosts
        .iter()
        .map(|host| locket.bucket(project, &host.name))
        .collect();
    let mut resources = Vec::new();
    for (host, name, key) in stated {
        let refused = |why: String| {
            Error::declared(format!(
                "invalid bucket `{name}` of host `{host}` in project `{project}`: {why}"
            ))
        };
        let stored = locket.stored(project, host, name);
        let subject = subject(host, name);
        if stored.len() > LONGEST {
            return Err(refused(format!(
                "its name `{stored}` is longer than {LONGEST} characters"
            )));
        }
        if let Some(why) = federation::refused("provider", &subject)
            .or_else(|| federation::refused("pool", &locket.pool()))
        {
            return Err(refused(why));
        }
        if !names.insert(stored.clone()) {
            return Err(refused(format!(
                "its name `{stored}` is another bucket's of the locket"
            )));
        }
        let region = hosts
            .iter()
            .find(|cloud| cloud.name == host)
            .or_else(|| hosts.first())
            .map(|cloud| cloud.zone.region())
            .ok_or_else(|| {
                refused(String::from(
                    "the project holds no cloud host whose region it takes",
                ))
            })?;
        let (host, name) = (host.to_owned(), name.to_owned());
        resources.push((
            Kind::Provider {
                host: host.clone(),
                name: name.clone(),
            },
            fields(json!({
                DISABLED: false,
                ISSUER_URI: federation::ISSUER,
                JWKS: federation::jwks(key, &subject),
                CONDITION: federation::condition(&subject),
            })),
        ));
        resources.push((
            Kind::HostBucket { host, name },
            fields(json!({
                LOCATION: region.to_uppercase(),
                SOFT_DELETE: RETENTION,
                MEMBERS: [federation::principal(number, &locket.pool(), &subject)],
            })),
        ));
    }
    if !resources.is_empty() {
        resources.push((Kind::Pool, fields(json!({ DISABLED: false }))));
    }
    Ok(resources)
}

/// A bucket's IAM policy, as Cloud Storage answers it.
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

impl Client<'_> {
    /// Returns the locket's buckets of hosts among `buckets`, the project's: each `scope`
    /// declares listed, with the members of its [`ROLE`], and noted when its newest snapshot is
    /// missing or late, or failed while the project's account file states a number other than
    /// `number`, the project's as its pool's name holds it; each other one noted, so no plan
    /// removes it.
    pub(super) async fn stored_buckets(
        &self,
        buckets: &[Held],
        scope: &[&Kind],
        number: Option<u64>,
    ) -> Call<(Vec<Listed>, Vec<Note>, Vec<(ResourceKind, Failure)>)> {
        let (mut listed, mut notes, mut failed) = (Vec::new(), Vec::new(), Vec::new());
        for bucket in buckets {
            if !self.locket.labels(&bucket.labels) {
                continue;
            }
            let (Some(host), Some(name)) = (
                bucket.labels.get(HOST_LABEL),
                bucket.labels.get(BUCKET_LABEL),
            ) else {
                continue;
            };
            let kind = Kind::HostBucket {
                host: host.clone(),
                name: name.clone(),
            };
            if !scope.contains(&&kind) {
                let text = format!(
                    "project `{}` holds bucket `{}` of host `{host}`, which deploy never removes",
                    self.project, bucket.name
                );
                notes.push(Note { kind: None, text });
                continue;
            }
            let stated = self.buckets.get(&(host.clone(), name.clone()));
            if let (Some(_), Some(held), Some(stated)) = (stated, number, self.number)
                && held != stated
            {
                let refused = format!(
                    "project `{}` has the number {held}, not {stated}, which its account file \
                     states",
                    self.project
                );
                failed.push((ResourceKind::GoogleCloud(kind), Failure::Refused(refused)));
                continue;
            }
            if let Some(Bucket { every, .. }) = stated {
                let text = match self.newest(&bucket.name).await? {
                    None => Some(String::from("no snapshot")),
                    Some(newest) => {
                        let age = Timestamp::now().duration_since(newest);
                        (age > *every * 2).then(|| {
                            format!(
                                "newest snapshot is {} old, over twice its interval of {}",
                                friendly(age),
                                friendly(*every)
                            )
                        })
                    }
                };
                notes.extend(text.map(|text| Note {
                    kind: Some(ResourceKind::GoogleCloud(kind.clone())),
                    text,
                }));
            }
            listed.push(self.bucket_listed(kind, bucket).await?);
        }
        Ok((listed, notes, failed))
    }

    /// Returns when the newest snapshot of the bucket `name` was written, when it holds one.
    async fn newest(&self, name: &str) -> Call<Option<Timestamp>> {
        let query = [
            ("prefix", SNAPSHOTS),
            ("fields", "items(timeCreated),nextPageToken"),
        ];
        let request = self.http.get(self.url(&format!("storage/v1/b/{name}/o")));
        let request = self.authorized(request.query(&query)).await?;
        let (objects, _): (Vec<Created>, _) = google::list::<Storage, _>(request).await?;
        Ok(objects.into_iter().map(|object| object.created).max())
    }

    /// Returns `bucket`, of `kind`, as the plan holds it: its location, its soft delete's
    /// retention in seconds, null for none, and the members of its [`ROLE`].
    pub(super) async fn bucket_listed(&self, kind: Kind, bucket: &Held) -> Call<Listed> {
        let retention = bucket.soft_delete.as_ref().and_then(|policy| {
            let seconds = policy.retention.parse::<u64>().ok();
            seconds.filter(|seconds| *seconds > 0)
        });
        Ok(Listed {
            kind: ResourceKind::GoogleCloud(kind),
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

    /// Creates `host`'s bucket `name`, marked as the locket's, the host's and the bucket's.
    pub(super) async fn create_host_bucket(
        &self,
        host: &str,
        name: &str,
        fields: &Fields<Json>,
    ) -> Call<Listed> {
        let bucket = self.locket.stored(&self.project, host, name);
        let labels = json!({ mark::LABEL: self.locket.id, HOST_LABEL: host, BUCKET_LABEL: name });
        let kind = Kind::HostBucket {
            host: host.to_owned(),
            name: name.to_owned(),
        };
        self.create_bucket(kind, &bucket, labels, fields).await
    }

    /// Creates the bucket `bucket`, of `kind`, labelled `labels`, at the location `fields`
    /// states, with their soft delete, and sets the members of its [`ROLE`].
    pub(super) async fn create_bucket(
        &self,
        kind: Kind,
        bucket: &str,
        labels: Json,
        fields: &Fields<Json>,
    ) -> Call<Listed> {
        let location = fields.get(LOCATION).and_then(Json::as_str).ok_or_else(|| {
            Failure::Refused(format!("missing `{LOCATION}` of bucket `{bucket}`"))
        })?;
        let body = json!({
            "name": bucket,
            "location": location,
            "labels": labels,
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
            .map_err(|failure| failure.context(&format!("failed to create bucket `{bucket}`")))?;
        self.set_members(bucket, fields).await?;
        self.read_bucket(kind, bucket).await
    }

    /// Sets the bucket held as `held` to the fields of `fields` that differ: its soft delete,
    /// and the members of its [`ROLE`].
    pub(super) async fn update_bucket(
        &self,
        kind: &Kind,
        held: &Listed,
        fields: &Fields<Json>,
    ) -> Call<Listed> {
        let name = &held.id;
        if fields.contains_key(SOFT_DELETE) {
            let body = json!({ "softDeletePolicy": soft_delete(fields) });
            let url = self.url(&format!("storage/v1/b/{name}"));
            self.storage(self.http.patch(url).json(&body)).await?;
        }
        if fields.contains_key(MEMBERS) {
            self.set_members(name, fields).await?;
        }
        self.read_bucket(kind.clone(), name).await
    }

    /// Returns the bucket `name`, of `kind`, as the plan holds it.
    async fn read_bucket(&self, kind: Kind, name: &str) -> Call<Listed> {
        let request = self.http.get(self.url(&format!("storage/v1/b/{name}")));
        let request = self.authorized(request).await?;
        let (bucket, _): (Held, _) = http::call::<Storage, _>(request).await?;
        self.bucket_listed(kind, &bucket).await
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

/// Returns the soft delete policy of `fields`, as Cloud Storage takes it: the retention in
/// seconds, as text, `0` for none.
fn soft_delete(fields: &Fields<Json>) -> Json {
    let seconds = fields.get(SOFT_DELETE).and_then(Json::as_u64).unwrap_or(0);
    json!({ "retentionDurationSeconds": seconds.to_string() })
}

/// Each bucket hosts state in a project, by its host and name.
pub(crate) type Stated = BTreeMap<(String, String), Bucket>;
