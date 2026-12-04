//! The buckets a host's services write, each a bucket the locket requires of a host: in the
//! project the mapping places it, `<project>-<locket>-<host>-<name>`, its role's one member the
//! federated principal of the subject `<host>-<name>` of the locket's pool, which the bucket's
//! own provider admits a token of ([`PoolProvider`](super::PoolProvider)).
//!
//! A bucket keeps the location it was created in. `deploy` never removes one: once no host
//! requires it, it is noted and kept. Each bucket fails while the project's number, as the pool's
//! name holds it, is not the one its file states.

use super::store_bucket::{self, BucketState};
use super::{GoogleCloud, Key, written, written_key};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused, Undeclared};
use crate::google_cloud::{BUCKET_LABEL, HOST_LABEL, federation};
use crate::http::{Call, Failure};

/// A host's bucket, by `<host>/<name>`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HostBucket;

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

    /// Lists each bucket of the locket's marked as a host's, with the members of its role;
    /// fails each while the project's number, as its pool's name holds it, is not the one its
    /// file states.
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Key, Known<BucketState>)],
    ) -> Call<Listing<Self>> {
        let number = c.read_pool().await?.and_then(|pool| pool.number());
        let mut listing = Listing::default();
        for bucket in c.read_buckets().await? {
            if !c.locket.labels(&bucket.labels) {
                continue;
            }
            let (Some(host), Some(name)) = (
                bucket.labels.get(HOST_LABEL),
                bucket.labels.get(BUCKET_LABEL),
            ) else {
                continue;
            };
            let key = Key::Marked(format!("{host}/{name}"));
            let stated = declared.iter().any(|(declared, _)| *declared == key);
            if let (true, Some(held)) = (stated, number)
                && held != c.number
            {
                let refused = format!(
                    "project `{}` has the number {held}, not {}, which its file states",
                    c.project, c.number
                );
                listing.failed.push((key, Failure::Refused(refused)));
                continue;
            }
            listing
                .held
                .push(store_bucket::read(c, &key, &bucket).await?);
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
        store_bucket::create(c, key, &bucket, Some((host, name)), desired).await
    }

    /// Sets the soft delete and the members of the role that differ.
    async fn update(
        c: &Client<'_, Self>,
        held: &Held<Self>,
        desired: &BucketState,
    ) -> Call<Held<Self>> {
        store_bucket::update(c, held, desired).await
    }
}
