//! The buckets a host's services write, each a bucket the locket requires of a host: in the
//! project the mapping places it, `<project>-<locket>-<host>-<name>`, its role's one member the
//! federated principal of the subject `<host>-<name>` of the locket's pool, which the bucket's
//! own provider admits a token of ([`PoolProvider`](super::PoolProvider)).
//!
//! A bucket keeps the location it was created in. `deploy` never removes one: once no host
//! requires it, it is noted and kept. Each bucket fails while the project's number, as the pool's
//! name holds it, is not the one its file states.
//!
//! A list reads, of each required bucket of an interval the project holds, when its newest
//! snapshot was written: it notes a bucket that holds none, and one whose newest is older than
//! twice the interval.

use google_cloud_storage::model::Bucket;
use jiff::{SignedDuration, Span, SpanRound, Timestamp, Unit};
use serde::Serialize;

use super::{GoogleCloud, Key, written, written_key};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused, Undeclared};
use crate::google_cloud::storage::{self, RETENTION};
use crate::google_cloud::{BUCKET_LABEL, HOST_LABEL, federation};
use crate::http::{Call, Failure, Refusal};
use crate::mark;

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

/// A host's bucket, by `<host>/<name>`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HostBucket;

/// A host's bucket's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BucketState {
    /// Its location, as `US-CENTRAL1`, which only its creation sets.
    pub(crate) location: String,
    /// How long an object deleted from it stays restorable, in seconds; `None` for no soft delete.
    pub(crate) soft_delete: Option<u64>,
    /// The members of its role, sorted.
    pub(crate) members: Vec<String>,
}

impl BucketState {
    /// Returns the state of `bucket`, whose role holds `members`.
    fn of(bucket: &Bucket, members: Vec<String>) -> BucketState {
        BucketState {
            location: bucket.location.clone(),
            soft_delete: storage::retention(bucket),
            members,
        }
    }

    /// Returns the state declared of a bucket the project holds as `held`, if it holds it, and
    /// otherwise created in `region`, whose role's one member is `member`: a bucket keeps the
    /// location it was created in.
    pub(super) fn declared(held: Option<&BucketState>, region: &str, member: String) -> Self {
        BucketState {
            location: held.map_or_else(|| region.to_uppercase(), |held| held.location.clone()),
            soft_delete: Some(RETENTION),
            members: vec![member],
        }
    }
}

impl Kind for HostBucket {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = BucketState;

    const NAME: &'static str = "host_bucket";
    const AFTER: &[&'static str] = &["provider"];
    const UNDECLARED: Undeclared<BucketState> = Undeclared::Keep;

    /// Each bucket the locket's hosts state in the project, its role's one member the principal
    /// of its subject, which names the project by the number its file states.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<BucketState>)>, Refused> {
        let pool = cx.locket().owner.pool();
        Ok(written(cx)?
            .into_iter()
            .map(|bucket| {
                let key = written_key(bucket);
                let held = cx.observed.get::<HostBucket>(cx.account, &key);
                let member = federation::principal(cx.file.number, &pool, &bucket.subject());
                let state =
                    BucketState::declared(held.map(|held| &held.state), &bucket.region, member);
                (key, Known::Now(state))
            })
            .collect())
    }

    /// Lists each bucket of the locket's marked as a host's, with the members of its role,
    /// noting a required one whose newest snapshot is missing or late; fails each while the
    /// project's number, as its pool's name holds it, is not the one its file states.
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Key, Known<BucketState>)],
    ) -> Call<Listing<Self>> {
        let number = c.read_pool().await?.and_then(|pool| pool.number());
        let mut listing = Listing::default();
        for bucket in c.read_buckets().await? {
            let (Some(owner), Some(host), Some(name)) = (
                bucket.labels.get(mark::LABEL),
                bucket.labels.get(HOST_LABEL),
                bucket.labels.get(BUCKET_LABEL),
            ) else {
                continue;
            };
            let key = Key::Marked(format!("{host}/{name}"));
            if !c.locket.labels(&bucket.labels) {
                listing.foreign.push((key, owner.clone()));
                continue;
            }
            let stated = declared.iter().any(|(declared, _)| *declared == key);
            if let (true, Some(held)) = (stated, number)
                && held != c.number
            {
                let refused = Refusal::Number {
                    project: c.project.clone(),
                    held,
                    stated: c.number,
                };
                listing.failed.push((key, Failure::Refused(refused)));
                continue;
            }
            if let (true, Some(every)) = (stated, c.intervals.get(&format!("{host}/{name}"))) {
                let late = match c.newest(storage::name(&bucket)).await? {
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
                listing
                    .notes
                    .extend(late.map(|late| format!("`{key}`: {late}")));
            }
            listing.held.push(read(c, &key, &bucket).await?);
        }
        Ok(listing)
    }

    async fn create(c: &Client<'_, Self>, key: &Key, desired: &BucketState) -> Call<Held<Self>> {
        let Key::Marked(stated) = key else {
            unreachable!("a declared bucket is marked")
        };
        let (host, name) = stated
            .split_once('/')
            .expect("a host's bucket is keyed `<host>/<name>`");
        let bucket = c.locket.stored(&c.project, host, name);
        create(c, key, &bucket, (host, name), desired).await
    }

    /// Sets the soft delete and the members of the role that differ.
    async fn update(
        c: &Client<'_, Self>,
        held: &Held<Self>,
        desired: &BucketState,
    ) -> Call<Held<Self>> {
        update(c, held, desired).await
    }
}

/// Creates the bucket `name`, at `key`, as `desired`, labelled the locket's and its host's
/// bucket `(host, bucket)`, its role's members set; returns it as held.
async fn create(
    c: &crate::google_cloud::Client,
    key: &Key,
    name: &str,
    (host, bucket): (&str, &str),
    desired: &BucketState,
) -> Call<Held<HostBucket>> {
    let labels = [
        (mark::LABEL, c.locket.id.clone()),
        (HOST_LABEL, host.to_owned()),
        (BUCKET_LABEL, bucket.to_owned()),
    ];
    let bucket = storage::private(labels, &desired.location, desired.soft_delete);
    let bucket = c.create_bucket(name, bucket).await?;
    let members = c.set_members(name, &desired.members).await?;
    Ok(held(key, &bucket, members))
}

/// Sets the soft delete and the members of the role of `held_` that differ from `desired`, and
/// returns it as held.
async fn update(
    c: &crate::google_cloud::Client,
    held_: &Held<HostBucket>,
    desired: &BucketState,
) -> Call<Held<HostBucket>> {
    let mut state = held_.state.clone();
    if state.soft_delete != desired.soft_delete {
        let bucket = c.set_soft_delete(&held_.id, desired.soft_delete).await?;
        state.soft_delete = storage::retention(&bucket);
    }
    if state.members != desired.members {
        state.members = c.set_members(&held_.id, &desired.members).await?;
    }
    Ok(Held {
        state,
        ..held_.clone()
    })
}

/// Returns `bucket` as held at `key`, its role's members `members`.
fn held(key: &Key, bucket: &Bucket, members: Vec<String>) -> Held<HostBucket> {
    Held {
        key: key.clone(),
        id: storage::name(bucket).to_owned(),
        state: BucketState::of(bucket, members),
    }
}

/// Returns `bucket` as held at `key`, with the members of its role read.
async fn read(
    c: &crate::google_cloud::Client,
    key: &Key,
    bucket: &Bucket,
) -> Call<Held<HostBucket>> {
    let members = c.members(storage::name(bucket)).await?;
    Ok(held(key, bucket, members))
}
