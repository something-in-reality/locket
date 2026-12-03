//! The bucket `<project>-<locket>` that backs the blob store of the locket's store hosts in a
//! project, and each bucket of no mark, which nothing declares.
//!
//! The locket's bucket is created in the region of the project's first store host, which it
//! keeps, with soft delete of 90 days, its service account the one member of its role. `deploy`
//! never removes it: the list holds it only while the locket declares it, and notes it otherwise.
//! A staging bucket is the [`Staging`](super::Staging)'s.

use serde::Serialize;

use super::{Found, GoogleCloud, Key, declared, google};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::Collection;
use crate::google_cloud::bucket::{self as storage, RETENTION};
use crate::http::Call;
use crate::mark;

/// The locket's bucket, by its name, and each bucket of no mark.
#[derive(Debug, Clone, Copy)]
pub struct Bucket;

/// A bucket's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BucketState {
    /// Its location, as `US-CENTRAL1`, which only its creation sets.
    pub location: String,
    /// How long an object deleted from it stays restorable, in seconds; `None` for no soft delete.
    pub soft_delete: Option<u64>,
    /// The members of its role, sorted; read of the locket's bucket alone.
    pub members: Vec<String>,
}

impl BucketState {
    /// Returns the state of `bucket`, whose role holds `members`.
    fn of(bucket: &storage::Bucket, members: Vec<String>) -> BucketState {
        BucketState {
            location: bucket.location.clone(),
            soft_delete: bucket.retention(),
            members,
        }
    }
}

impl Kind for Bucket {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = BucketState;

    const NAME: &'static str = "bucket";
    const AFTER: &[&'static str] = &["service_account"];

    /// The bucket, where a store host runs in the project, in the first store host's region, or
    /// the location the project holds it in.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<BucketState>)>, Refused> {
        let (locket, hosts) = declared(cx)?;
        let Some(first) = hosts.iter().find(|host| host.store) else {
            return Ok(Vec::new());
        };
        let key = Key::Marked(declaration::google_cloud::bucket(cx.account, &locket.name));
        let location = cx.observed.get::<Bucket>(cx.account, &key).map_or_else(
            || first.zone.region().to_uppercase(),
            |held| held.state.location.clone(),
        );
        let state = BucketState {
            location,
            soft_delete: Some(RETENTION),
            members: vec![format!("serviceAccount:{}", locket.email(cx.account))],
        };
        Ok(vec![(key, Known::Now(state))])
    }

    /// Lists the buckets of no mark, and the locket's bucket with the members of its role while
    /// `declared` holds it, noting it otherwise.
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Key, Known<BucketState>)],
    ) -> Call<Listing<Self>> {
        let buckets = c.project_buckets().await?;
        let name = declaration::google_cloud::bucket(&c.project, &c.locket.name);
        let declared = (declared.iter()).any(|(key, _)| *key == Key::Marked(name.clone()));
        let mut kept = None;
        let found: Vec<Found<BucketState>> = buckets
            .into_iter()
            .map(|bucket| {
                let mark = bucket.labels.get(mark::LABEL).cloned();
                let ours = bucket.name == name && mark.as_deref() == Some(c.locket.id.as_str());
                if ours && !declared {
                    kept = Some(format!(
                        "`{name}` is the locket's bucket, which deploy never removes"
                    ));
                }
                Found {
                    own: (ours && declared).then(|| bucket.name.clone()),
                    id: bucket.name.clone(),
                    location: None,
                    mark,
                    google: google(bucket.labels.keys()),
                    state: BucketState::of(&bucket, Vec::new()),
                    name: bucket.name,
                }
            })
            .collect();
        let mut listing = c.sorted::<Bucket>(found)?;
        for held in &mut listing.held {
            if matches!(held.key, Key::Marked(_)) {
                held.state.members = c.members(&held.id).await?;
            }
        }
        listing.notes.extend(kept);
        Ok(listing)
    }

    async fn create(c: &Client<'_, Self>, key: &Key, desired: &BucketState) -> Call<Held<Self>> {
        let Key::Marked(name) = key else {
            unreachable!("a declared bucket is marked")
        };
        let BucketState {
            location,
            soft_delete,
            members,
        } = desired;
        let bucket = c
            .insert_bucket(name, location, *soft_delete, members)
            .await?;
        held(c, key, &bucket).await
    }

    /// Sets the soft delete and the members of the role that differ.
    async fn update(
        c: &Client<'_, Self>,
        held_: &Held<Self>,
        desired: &BucketState,
    ) -> Call<Held<Self>> {
        if held_.state.soft_delete != desired.soft_delete {
            c.patch_soft_delete(&held_.id, desired.soft_delete).await?;
        }
        if held_.state.members != desired.members {
            c.set_members(&held_.id, &desired.members).await?;
        }
        let bucket = c.get_bucket(&held_.id).await?;
        held(c, &held_.key, &bucket).await
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        c.remove(Collection::Bucket, None, &held.id).await
    }
}

/// Returns `bucket`, the locket's, as held, with the members of its role.
async fn held(
    c: &crate::google_cloud::Client<'_>,
    key: &Key,
    bucket: &storage::Bucket,
) -> Call<Held<Bucket>> {
    Ok(Held {
        key: key.clone(),
        id: bucket.name.clone(),
        state: BucketState::of(bucket, c.members(&bucket.name).await?),
    })
}
