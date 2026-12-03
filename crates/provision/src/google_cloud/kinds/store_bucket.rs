//! The bucket `<project>-<locket>` that backs the blob store of the locket's store hosts in a
//! project.
//!
//! The bucket is created in the region of the project's first store host, which it keeps, with
//! soft delete of 90 days, its service account the one member of its role. `deploy` never
//! removes it: once no store host runs in the project, it is noted and kept.

use google_cloud_storage::model::Bucket;
use serde::Serialize;

use super::{GoogleCloud, Key, declared};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused, Undeclared};
use crate::google_cloud::storage::{self, RETENTION};
use crate::google_cloud::{BUCKET_LABEL, HOST_LABEL};
use crate::http::Call;
use crate::mark;

/// The bucket of the locket's store hosts, by its name.
#[derive(Debug, Clone, Copy)]
pub struct StoreBucket;

/// A bucket's fields: the store hosts' bucket's and a host's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BucketState {
    /// Its location, as `US-CENTRAL1`, which only its creation sets.
    pub location: String,
    /// How long an object deleted from it stays restorable, in seconds; `None` for no soft delete.
    pub soft_delete: Option<u64>,
    /// The members of its role, sorted.
    pub members: Vec<String>,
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

impl Kind for StoreBucket {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = BucketState;

    const NAME: &'static str = "store_bucket";
    const AFTER: &[&'static str] = &["service_account"];
    const UNDECLARED: Undeclared<BucketState> = Undeclared::Keep;

    /// The bucket, where a store host runs in the project, in the first store host's region, or
    /// the location the project holds it in.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<BucketState>)>, Refused> {
        let (locket, hosts) = declared(cx)?;
        let Some(first) = hosts.iter().find(|host| host.store) else {
            return Ok(Vec::new());
        };
        let key = Key::Marked(declaration::google_cloud::bucket(cx.account, &locket.name));
        let held = cx.observed.get::<StoreBucket>(cx.account, &key);
        let member = format!("serviceAccount:{}", locket.email(cx.account));
        let state =
            BucketState::declared(held.map(|held| &held.state), first.zone.region(), member);
        Ok(vec![(key, Known::Now(state))])
    }

    /// Lists the locket's bucket, with the members of its role.
    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<BucketState>)]) -> Call<Listing<Self>> {
        let name = declaration::google_cloud::bucket(&c.project, &c.locket.name);
        let ours = (c.read_buckets().await?.into_iter())
            .find(|bucket| storage::name(bucket) == name && c.locket.labels(&bucket.labels));
        let mut listing = Listing::default();
        if let Some(bucket) = ours {
            listing
                .held
                .push(read(c, &Key::Marked(name), &bucket).await?);
        }
        Ok(listing)
    }

    async fn create(c: &Client<'_, Self>, key: &Key, desired: &BucketState) -> Call<Held<Self>> {
        let Key::Marked(name) = key else {
            unreachable!("a declared bucket is marked")
        };
        create(c, key, name, None, desired).await
    }

    /// Sets the soft delete and the members of the role that differ.
    async fn update(
        c: &Client<'_, Self>,
        held_: &Held<Self>,
        desired: &BucketState,
    ) -> Call<Held<Self>> {
        update(c, held_, desired).await
    }
}

/// Creates the bucket `name`, at `key`, as `desired`, labelled the locket's and, for a host's
/// bucket, its host's bucket `(host, bucket)`, its role's members set; returns it as held.
pub(super) async fn create<K: Kind<Key = Key, State = BucketState>>(
    c: &crate::google_cloud::Client<'_>,
    key: &Key,
    name: &str,
    host: Option<(&str, &str)>,
    desired: &BucketState,
) -> Call<Held<K>> {
    let labels = [(mark::LABEL, c.locket.id.clone())]
        .into_iter()
        .chain(host.into_iter().flat_map(|(host, bucket)| {
            [
                (HOST_LABEL, host.to_owned()),
                (BUCKET_LABEL, bucket.to_owned()),
            ]
        }));
    let bucket = storage::private(labels, &desired.location, desired.soft_delete);
    let bucket = c.create_bucket(name, bucket).await?;
    let members = c.set_members(name, &desired.members).await?;
    Ok(held(key, &bucket, members))
}

/// Sets the soft delete and the members of the role of `held_` that differ from `desired`, and
/// returns it as held.
pub(super) async fn update<K: Kind<Key = Key, State = BucketState>>(
    c: &crate::google_cloud::Client<'_>,
    held_: &Held<K>,
    desired: &BucketState,
) -> Call<Held<K>> {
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
fn held<K: Kind<Key = Key, State = BucketState>>(
    key: &Key,
    bucket: &Bucket,
    members: Vec<String>,
) -> Held<K> {
    Held {
        key: key.clone(),
        id: storage::name(bucket).to_owned(),
        state: BucketState::of(bucket, members),
    }
}

/// Returns `bucket` as held at `key`, with the members of its role read.
pub(super) async fn read<K: Kind<Key = Key, State = BucketState>>(
    c: &crate::google_cloud::Client<'_>,
    key: &Key,
    bucket: &Bucket,
) -> Call<Held<K>> {
    let members = c.members(storage::name(bucket)).await?;
    Ok(held(key, bucket, members))
}
