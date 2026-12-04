//! The locket's workload identity pool in a project, `locket-<locket>`, marked as the locket's
//! by its description, whose providers admit its hosts' tokens of their buckets
//! ([`federation`](crate::google_cloud::federation)). Google keeps a deleted pool's id for 30
//! days, so it is never deleted: once nothing declares it, it is disabled, and declared again
//! enabled.

use serde::Serialize;

use super::{GoogleCloud, Key, written};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused, Undeclared};
use crate::google_cloud::federation;
use crate::http::Call;

/// The locket's pool, by its id.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pool;

/// A pool's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PoolState {
    /// Whether it is disabled, so its providers admit no token.
    pub(crate) disabled: bool,
}

/// Returns `pool` as held.
fn held(pool: &federation::Held) -> Held<Pool> {
    Held {
        key: Key::Marked(pool.id().to_owned()),
        id: pool.id().to_owned(),
        state: PoolState {
            disabled: pool.disabled,
        },
    }
}

impl Kind for Pool {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = PoolState;

    const NAME: &'static str = "pool";
    const UNDECLARED: Undeclared<PoolState> = Undeclared::Retire(|_| PoolState { disabled: true });

    /// The pool, enabled, where a host states a bucket in the project.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<PoolState>)>, Refused> {
        let pool = cx.locket().owner.pool();
        let state = PoolState { disabled: false };
        Ok((!written(cx)?.is_empty())
            .then_some((Key::Marked(pool), Known::Now(state)))
            .into_iter()
            .collect())
    }

    /// Lists the locket's pool, and another locket's of its id.
    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<PoolState>)]) -> Call<Listing<Self>> {
        let key = || Key::Marked(c.locket.pool());
        Ok(Listing {
            held: c.read_pool().await?.iter().map(held).collect(),
            foreign: (c.foreign_pool().await?.into_iter())
                .map(|owner| (key(), owner))
                .collect(),
            ..Listing::default()
        })
    }

    /// Disabling one makes its providers admit no token.
    fn effect(_: &Key, _: &PoolState, desired: Option<&PoolState>) -> Option<&'static str> {
        desired
            .is_some_and(|desired| desired.disabled)
            .then_some("its providers admit no token")
    }

    async fn create(c: &Client<'_, Self>, _: &Key, desired: &PoolState) -> Call<Held<Self>> {
        let created = c.create_pool().await?;
        match desired.disabled == created.disabled {
            true => Ok(held(&created)),
            false => Ok(held(&c.set_pool(desired.disabled).await?)),
        }
    }

    async fn update(c: &Client<'_, Self>, _: &Held<Self>, desired: &PoolState) -> Call<Held<Self>> {
        Ok(held(&c.set_pool(desired.disabled).await?))
    }
}
