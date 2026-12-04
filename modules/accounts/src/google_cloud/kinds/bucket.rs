//! A bucket of no mark, which nothing declares. The locket's own buckets are its store hosts'
//! ([`StoreBucket`](super::StoreBucket)), its hosts' ([`HostBucket`](super::HostBucket)), and
//! what an interrupted creation staged ([`Staging`](super::Staging)).

use super::{Found, GoogleCloud, Key, google};
use crate::engine::{Client, Held, Kind, Known, Listing};
use crate::google_cloud::storage;
use crate::http::Call;
use crate::mark;

/// A bucket of no mark, by its name.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bucket;

impl Kind for Bucket {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = ();

    const NAME: &'static str = "bucket";

    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<()>)]) -> Call<Listing<Self>> {
        let buckets = c.read_buckets().await?;
        c.sorted(buckets.iter().map(|bucket| Found {
            location: None,
            mark: bucket.labels.get(mark::LABEL).cloned(),
            google: google(bucket.labels.keys()),
            own: None,
            state: (),
            name: storage::name(bucket).to_owned(),
        }))
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        c.delete_bucket(&held.id).await
    }
}
