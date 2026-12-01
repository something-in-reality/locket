//! [`Provider`]: the calls the pass makes of one account's client, and [`DynProvider`], the same
//! calls over [`resource::Kind`], which [`Accounts`](crate::Accounts) holds one of per account.
//!
//! A provider module implements [`Provider`] on its `Client`, with the provider's wire behind it:
//! its requests, its answers read into [`Listed`] through [`http::parse`](crate::http::parse),
//! its paging, and its errors read into a [`Failure`](crate::Failure): an object the provider
//! answers does not exist as [`Failure::Absent`](crate::Failure::Absent), a rate limit as
//! [`Failure::Limited`](crate::Failure::Limited). The plan and the pass reach a provider through
//! nothing else.

use std::fmt;
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use serde_json::Value as Json;

use crate::http::Call;
use crate::plan::{Fields, Listed, Listing};
use crate::resource;

/// The calls of one account's client.
pub(crate) trait Provider: fmt::Debug {
    /// The provider's kind of resource.
    type Kind;

    /// The least time between two writes of the provider's token, which the token's
    /// [`Pace`](crate::http::Pace) keeps: none.
    const WRITE_GAP: Duration = Duration::ZERO;

    /// Returns `kind` as the provider's, or `None` for another provider's.
    fn kind(kind: &resource::Kind) -> Option<&Self::Kind>;

    /// Lists every resource the account holds of the kinds the provider creates on request, and
    /// of `scope`, the kinds the account declares, each with its fields as held, with the paths
    /// of the answers' members belmont's types do not read.
    async fn read(&self, scope: &[&Self::Kind]) -> Call<Listing>;

    /// Creates `kind` with `fields`, and returns it as the provider then holds it: from the
    /// answer to the create, or read again where the answer does not hold it.
    async fn create(&self, kind: &Self::Kind, fields: &Fields<Json>) -> Call<Listed>;

    /// Sets `fields` of `kind`, held as `held`, and returns it as the provider then holds it: from
    /// the answer to the update, or read again where the answer does not hold it.
    async fn update(&self, kind: &Self::Kind, held: &Listed, fields: &Fields<Json>)
    -> Call<Listed>;

    /// Deletes `kind`, held as `id`; [`Failure::Absent`](crate::Failure::Absent) when the
    /// provider holds none.
    async fn delete(&self, kind: &Self::Kind, id: &str) -> Call<()>;
}

/// [`Provider`] over [`resource::Kind`], with its futures boxed: what
/// [`Accounts`](crate::Accounts) holds of each account's client.
pub(crate) trait DynProvider: fmt::Debug {
    /// [`Provider::read`] of the provider's kinds of `scope`.
    fn read<'a>(&'a self, scope: &'a [&'a resource::Kind]) -> LocalBoxFuture<'a, Call<Listing>>;

    /// [`Provider::create`].
    fn create<'a>(
        &'a self,
        kind: &'a resource::Kind,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Call<Listed>>;

    /// [`Provider::update`].
    fn update<'a>(
        &'a self,
        kind: &'a resource::Kind,
        held: &'a Listed,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Call<Listed>>;

    /// [`Provider::delete`].
    fn delete<'a>(&'a self, kind: &'a resource::Kind, id: &'a str) -> LocalBoxFuture<'a, Call<()>>;
}

/// Returns `kind` as `P`'s. An account's client is keyed by the provider of the kinds it holds,
/// so a kind reaches only its own provider's client.
fn own<P: Provider>(kind: &resource::Kind) -> &P::Kind {
    P::kind(kind).expect("a kind reaches its own provider's client")
}

impl<P: Provider> DynProvider for P {
    fn read<'a>(&'a self, scope: &'a [&'a resource::Kind]) -> LocalBoxFuture<'a, Call<Listing>> {
        Box::pin(async move {
            let scope: Vec<&P::Kind> = scope.iter().filter_map(|kind| P::kind(kind)).collect();
            Provider::read(self, &scope).await
        })
    }

    fn create<'a>(
        &'a self,
        kind: &'a resource::Kind,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Call<Listed>> {
        Box::pin(Provider::create(self, own::<P>(kind), fields))
    }

    fn update<'a>(
        &'a self,
        kind: &'a resource::Kind,
        held: &'a Listed,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Call<Listed>> {
        Box::pin(Provider::update(self, own::<P>(kind), held, fields))
    }

    fn delete<'a>(&'a self, kind: &'a resource::Kind, id: &'a str) -> LocalBoxFuture<'a, Call<()>> {
        Box::pin(Provider::delete(self, own::<P>(kind), id))
    }
}
