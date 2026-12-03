//! The buckets a host writes to, each `locket.buckets.<name>` of the host: in the project the
//! bucket names, `<project>-<locket>-<host>-<name>`, its role's one member the federated principal
//! of the subject `<host>-<name>` of the locket's pool, which the bucket's own provider admits a
//! token of ([`PoolProvider`](super::PoolProvider)).
//!
//! A bucket is created in its host's region when the host is a cloud host of the project, and
//! otherwise in the region of the project's first cloud host, and keeps that location. `deploy`
//! never removes one: once no host states it, it is noted and kept. Each bucket fails while the
//! project's number, as the pool's name holds it, is not the one its file states.
//!
//! A list reads, of each stated bucket the project holds, when its newest snapshot was written:
//! it notes a bucket that holds none, and one whose newest is older than twice the host's
//! `every`.

use jiff::{SignedDuration, Span, SpanRound, Timestamp, Unit};

use super::store_bucket::{self, BucketState};
use super::{GoogleCloud, Key, written};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused, Undeclared};
use crate::google_cloud::{BUCKET_LABEL, HOST_LABEL, federation};
use crate::http::{Call, Failure};

/// A host's bucket, by `<host>/<name>`.
#[derive(Debug, Clone, Copy)]
pub struct HostBucket;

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
        let pool = cx.locket()?.owner.pool();
        Ok(written(cx)?
            .into_iter()
            .map(|bucket| {
                let key = bucket.key();
                let held = cx.observed.get::<HostBucket>(cx.account, &key);
                let member = federation::principal(cx.file.number, &pool, &bucket.subject());
                let state =
                    BucketState::declared(held.map(|held| &held.state), &bucket.region, member);
                (key, Known::Now(state))
            })
            .collect())
    }

    /// Lists each bucket of the locket's marked as a host's, with the members of its role,
    /// noting a stated one whose newest snapshot is missing or late; fails each while the
    /// project's number, as its pool's name holds it, is not the one its file states.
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
            if let (true, Some(held), Some(stated)) = (stated, number, c.number)
                && held != stated
            {
                let refused = format!(
                    "project `{}` has the number {held}, not {stated}, which its file states",
                    c.project
                );
                listing.failed.push((key, Failure::Refused(refused)));
                continue;
            }
            if let Some(every) = c.stated.get(&(host.clone(), name.clone())) {
                let late = match c.newest(&bucket.name).await? {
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
            listing
                .held
                .push(store_bucket::held(c, &key, &bucket).await?);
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

    async fn delete(_: &Client<'_, Self>, _: &Held<Self>) -> Call<()> {
        unreachable!("a host's bucket is kept")
    }
}
