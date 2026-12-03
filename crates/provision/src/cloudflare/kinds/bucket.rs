//! The R2 buckets of the Cloudflare account.
//!
//! A bucket is keyed by its name. Its jurisdiction and location are set when it is created, so a
//! change of either replaces the bucket; its storage class is patched. A bucket whose file leaves
//! out the jurisdiction is in `default`, one without a storage class is `Standard`, and one
//! without a location is stated with the location Cloudflare placed it in. A held bucket the file
//! does not state is deleted, which Cloudflare refuses while the bucket holds objects.

use serde::Serialize;

use super::{Access, Cloudflare};
use crate::engine::{Context, Held, Known, Listing, Refused};
use crate::http::{Call, Failure};

use super::super::r2::{self, Jurisdiction, R2Bucket};
use super::Declaration;

/// A bucket of the Cloudflare account.
#[derive(Debug, Clone, Copy)]
pub struct Kind;

/// A bucket's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct State {
    /// Where its objects are stored.
    pub jurisdiction: Jurisdiction,
    /// The region it was created in, lower case.
    pub location: Option<String>,
    /// The storage class of newly uploaded objects.
    pub storage_class: String,
}

/// The storage class a bucket holds where none is stated.
const STANDARD: &str = "Standard";

/// Returns `bucket`, reached in `jurisdiction`.
fn held_bucket(jurisdiction: Jurisdiction, bucket: R2Bucket) -> Held<Kind> {
    let held = bucket
        .jurisdiction
        .as_deref()
        .and_then(|held| held.parse().ok())
        .unwrap_or(jurisdiction);
    Held {
        id: format!("{held}/{}", bucket.name),
        key: bucket.name,
        state: State {
            jurisdiction: held,
            location: bucket.location.map(|location| location.to_lowercase()),
            storage_class: bucket
                .storage_class
                .unwrap_or_else(|| String::from(STANDARD)),
        },
    }
}

/// Returns the client of the account, which a zone's file never reaches.
fn account(c: &Access) -> Call<&r2::Client> {
    c.account()
        .ok_or_else(|| Failure::Refused(String::from("a zone holds no bucket")))
}

impl crate::engine::Kind for Kind {
    type Provider = Cloudflare;
    type Key = String;
    type State = State;

    const NAME: &'static str = "r2_bucket";

    fn desired(cx: &Context<'_, Cloudflare>) -> Result<Vec<(String, Known<State>)>, Refused> {
        let Some(buckets) = cx.file.buckets(cx.account).map_err(Refused::new)? else {
            return Ok(Vec::new());
        };
        buckets
            .iter()
            .map(|(name, bucket)| {
                if !r2::valid(name) {
                    return Err(Refused::new(Declaration::Bucket {
                        account: cx.account.to_owned(),
                        name: name.clone(),
                    }));
                }
                let held = cx.observed.get::<Kind>(cx.account, name);
                let location = match (&bucket.location, held) {
                    (Some(location), _) => serde_json::to_value(location)
                        .ok()
                        .and_then(|location| location.as_str().map(str::to_owned)),
                    (None, held) => held.and_then(|held| held.state.location.clone()),
                };
                let storage_class = bucket
                    .storage_class
                    .and_then(|class| serde_json::to_value(class).ok())
                    .and_then(|class| class.as_str().map(str::to_owned))
                    .unwrap_or_else(|| String::from(STANDARD));
                let state = State {
                    jurisdiction: bucket.jurisdiction.unwrap_or_default(),
                    location,
                    storage_class,
                };
                Ok((name.clone(), Known::Now(state)))
            })
            .collect()
    }

    fn replaces(held: &State, desired: &State) -> bool {
        held.jurisdiction != desired.jurisdiction || held.location != desired.location
    }

    /// Lists the buckets in `default` and in each jurisdiction a declared bucket names.
    async fn list(
        c: &crate::engine::Client<'_, Self>,
        _: &[(Self::Key, Known<State>)],
    ) -> Call<Listing<Kind>> {
        let Some(client) = c.account() else {
            return Ok(Listing::default());
        };
        let mut listing = Listing::default();
        let mut unseen = crate::http::Unseen::new();
        for jurisdiction in client.jurisdictions() {
            let (buckets, unread) = client.buckets(*jurisdiction).await?;
            unseen.extend(unread);
            listing.held.extend(
                buckets
                    .into_iter()
                    .map(|bucket| held_bucket(*jurisdiction, bucket)),
            );
        }
        listing.notes = crate::http::unread(unseen);
        Ok(listing)
    }

    /// Creates the bucket in the jurisdiction `desired` names, with its location as the location
    /// hint.
    async fn create(
        c: &crate::engine::Client<'_, Self>,
        key: &String,
        desired: &State,
    ) -> Call<Held<Kind>> {
        let created = account(c)?
            .make(
                key,
                desired.jurisdiction,
                desired.location.as_deref(),
                Some(&desired.storage_class),
            )
            .await?;
        Ok(held_bucket(desired.jurisdiction, created))
    }

    /// Patches the storage class of `held`.
    async fn update(
        c: &crate::engine::Client<'_, Self>,
        held: &Held<Kind>,
        desired: &State,
    ) -> Call<Held<Kind>> {
        let jurisdiction = held.state.jurisdiction;
        let class = &desired.storage_class;
        let updated = account(c)?
            .set_class(jurisdiction, &held.key, class)
            .await?;
        Ok(held_bucket(jurisdiction, updated))
    }

    async fn delete(c: &crate::engine::Client<'_, Self>, held: &Held<Kind>) -> Call<()> {
        account(c)?.remove(held.state.jurisdiction, &held.key).await
    }
}
