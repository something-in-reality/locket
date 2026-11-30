//! [`Provider`]: the calls the pass makes of one provider's client, and [`DynProvider`], the same
//! calls over [`record::Kind`], which [`Accounts`](crate::Accounts) holds one of per account.
//!
//! A provider module implements [`Provider`] on its `Client`, with the provider's wire behind it:
//! its requests, its answers read into [`Listed`], its paging and its errors read into a
//! [`Failure`]. The plan and the pass reach a provider through nothing else.
//!
//! Each call runs in a [`Context`] under the `Provision` record that began it; the pass appends
//! that record before the call and the outcome after it. [`Provider::replace`] makes a resource
//! anew as one or two such calls, deleting what it replaces first.

use std::fmt;
use std::path::Path;

use futures_util::future::LocalBoxFuture;
use identity::Name;
use log::Offset;
use serde_json::Value as Json;

use crate::error::{Error, Result};
use crate::http::{Call, Failure};
use crate::pass::Event;
use crate::plan::{Fields, Listed};
use crate::record::{self, Action, Outcome, Provision, Resource};

/// What a call made: the provider's id of the resource, and the fields the provider assigned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Done {
    /// The provider's id.
    pub(crate) id: String,
    /// The fields the provider assigned: an address's IPv4 address.
    pub(crate) assigned: Fields<Json>,
}

impl From<String> for Done {
    /// Returns a call's result of `id`, with nothing assigned.
    fn from(id: String) -> Done {
        Done {
            id,
            assigned: Fields::new(),
        }
    }
}

/// Why a change ended short of what it asked: it failed, which stops the pass at its step, or a
/// record was not appended, which ends the pass with the error.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Stop {
    /// The change failed.
    #[error(transparent)]
    Failed(#[from] Failure),
    /// A record was not appended.
    #[error(transparent)]
    Append(#[from] Error),
}

/// The result of a change: what its last call made.
pub(crate) type Made = Result<Done, Stop>;

/// Where a change appends its records, reports, and holds the staging it failed to delete.
pub(crate) trait Journal {
    /// Appends `provision` and returns its offset.
    fn append<'a>(&'a mut self, provision: &'a Provision) -> LocalBoxFuture<'a, Result<Offset>>;

    /// Reports `event`.
    fn report(&mut self, event: Event);

    /// Holds `left`, staging whose deletion failed.
    fn leave(&mut self, left: String);
}

/// One resource's change as a provider makes it: the resource, what the plan holds of it, the
/// host it derives from with that host's stamped image, and the journal of the pass.
///
/// `Context<'_, ()>` makes records; `Context<'_>` is one call, and `offset` is the record that
/// began it.
pub(crate) struct Context<'a, R = Offset> {
    /// The record the call began with.
    pub(crate) offset: R,
    /// The resource.
    pub(crate) resource: &'a Resource,
    /// What the provider holds of it, as the plan read it.
    pub(crate) held: Option<&'a Listed>,
    /// The host whose `instance` table derives it.
    pub(crate) host: Option<&'a Name>,
    /// That host's stamped image.
    pub(crate) image: Option<&'a Path>,
    journal: &'a mut dyn Journal,
}

impl<R> Context<'_, R> {
    /// Reports `note`.
    pub(crate) fn note(&mut self, note: String) {
        self.journal.report(Event::Note(note));
    }

    /// Reports the resource's line: `word` and `detail`.
    pub(crate) fn line(&mut self, word: &'static str, detail: String) {
        self.journal
            .report(Event::Line(self.resource.clone(), word, detail));
    }

    /// Holds `left`, staging whose deletion failed.
    pub(crate) fn leave(&mut self, left: String) {
        self.journal.leave(left);
    }
}

impl<'a> Context<'a, ()> {
    /// Returns the context of `resource`'s change, held as `held`, of `host` with its `image`.
    pub(crate) fn new(
        resource: &'a Resource,
        held: Option<&'a Listed>,
        host: Option<&'a Name>,
        image: Option<&'a Path>,
        journal: &'a mut dyn Journal,
    ) -> Context<'a, ()> {
        Context {
            offset: (),
            resource,
            held,
            host,
            image,
            journal,
        }
    }

    /// Appends the resource's record of `action` with `outcome`, which no call follows.
    pub(crate) async fn append(&mut self, action: Action, outcome: Option<Outcome>) -> Result<()> {
        let provision = Provision {
            resource: self.resource.clone(),
            action,
            outcome,
        };
        self.journal.append(&provision).await.map(drop)
    }

    /// Makes one call of the resource: appends its record of `action`, makes `call` under the
    /// record's offset, and appends the outcome. Returns what the call made.
    pub(crate) async fn record(
        &mut self,
        action: Action,
        call: impl AsyncFnOnce(&mut Context<'_>) -> Call<Done>,
    ) -> Made {
        let mut provision = Provision {
            resource: self.resource.clone(),
            action,
            outcome: None,
        };
        let offset = self.journal.append(&provision).await?;
        let mut cx = Context {
            offset,
            resource: self.resource,
            held: self.held,
            host: self.host,
            image: self.image,
            journal: &mut *self.journal,
        };
        let made = call(&mut cx).await;
        provision.outcome = Some(match &made {
            Ok(done) => Outcome::Done(done.id.clone()),
            Err(failure) => Outcome::from(failure.clone()),
        });
        self.journal.append(&provision).await?;
        made.map_err(Stop::Failed)
    }
}

/// The calls of one provider's client.
pub(crate) trait Provider: fmt::Debug {
    /// The provider's kind of resource.
    type Kind;

    /// Returns `kind` as the provider's, or `None` for another provider's.
    fn kind(kind: &record::Kind) -> Option<&Self::Kind>;

    /// Lists every resource the account holds of the kinds its files declare and of `scope`, the
    /// kinds the cluster owns or has begun to create in it, each with its fields as held. A
    /// resource owned and not listed is gone.
    async fn read(&self, scope: &[&Self::Kind]) -> Call<Vec<Listed>>;

    /// Creates `kind` with `fields`, marked where its kind holds the cluster's id.
    async fn create(
        &self,
        cx: &mut Context<'_>,
        kind: &Self::Kind,
        fields: &Fields<Json>,
    ) -> Call<Done>;

    /// Sets `fields` of `kind`, held as `id`.
    async fn update(
        &self,
        cx: &mut Context<'_>,
        kind: &Self::Kind,
        id: &str,
        fields: &Fields<Json>,
    ) -> Call<Done>;

    /// Writes the cluster's id on `kind`, held as `id`, where its kind holds one.
    async fn mark(&self, cx: &mut Context<'_>, kind: &Self::Kind, id: &str) -> Call<Done>;

    /// Deletes `kind`, held as `id`.
    async fn delete(&self, cx: &mut Context<'_>, kind: &Self::Kind, id: &str) -> Call<Done>;

    /// Makes `kind` anew with `fields`: deletes `id`, the object it replaces, when there is one,
    /// then creates it, each a call under its own record.
    async fn replace(
        &self,
        cx: &mut Context<'_, ()>,
        kind: &Self::Kind,
        id: Option<&str>,
        fields: &Fields<Json>,
    ) -> Made {
        replace(self, cx, kind, id, fields).await
    }

    /// Deletes the staging a run left in the account, and returns what it deleted.
    async fn sweep(&self) -> Call<Vec<String>> {
        Ok(Vec::new())
    }

    /// Returns the output of the first serial port of `kind`, declared with `fields`.
    async fn serial_output(&self, _: &Self::Kind, _: &Fields<Json>) -> Call<String> {
        Err(Failure::Refused(String::from(
            "its provider holds no serial output",
        )))
    }
}

/// [`Provider::replace`]'s default: deletes `id` when there is one, then creates `kind`.
pub(crate) async fn replace<P: Provider + ?Sized>(
    provider: &P,
    cx: &mut Context<'_, ()>,
    kind: &P::Kind,
    id: Option<&str>,
    fields: &Fields<Json>,
) -> Made {
    if let Some(id) = id {
        cx.record(Action::Delete, async |cx| {
            provider.delete(cx, kind, id).await
        })
        .await?;
        cx.line("deleted", id.to_owned());
    }
    cx.record(Action::Create, async |cx| {
        provider.create(cx, kind, fields).await
    })
    .await
}

/// [`Provider`] over [`record::Kind`], with its futures boxed: what [`Accounts`](crate::Accounts)
/// holds of each account's client. A create is a [`Provider::replace`] of nothing.
pub(crate) trait DynProvider: fmt::Debug {
    /// [`Provider::read`] of the provider's kinds of `scope`.
    fn read<'a>(&'a self, scope: &'a [&'a record::Kind]) -> LocalBoxFuture<'a, Call<Vec<Listed>>>;

    /// [`Provider::update`].
    fn update<'a>(
        &'a self,
        cx: &'a mut Context<'_>,
        kind: &'a record::Kind,
        id: &'a str,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Call<Done>>;

    /// [`Provider::mark`].
    fn mark<'a>(
        &'a self,
        cx: &'a mut Context<'_>,
        kind: &'a record::Kind,
        id: &'a str,
    ) -> LocalBoxFuture<'a, Call<Done>>;

    /// [`Provider::delete`].
    fn delete<'a>(
        &'a self,
        cx: &'a mut Context<'_>,
        kind: &'a record::Kind,
        id: &'a str,
    ) -> LocalBoxFuture<'a, Call<Done>>;

    /// [`Provider::replace`].
    fn replace<'a>(
        &'a self,
        cx: &'a mut Context<'_, ()>,
        kind: &'a record::Kind,
        id: Option<&'a str>,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Made>;

    /// [`Provider::sweep`].
    fn sweep(&self) -> LocalBoxFuture<'_, Call<Vec<String>>>;

    /// [`Provider::serial_output`].
    fn serial_output<'a>(
        &'a self,
        kind: &'a record::Kind,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Call<String>>;
}

/// Returns `kind` as `P`'s. An account's client is keyed by the provider of the kinds it holds,
/// so a kind reaches only its own provider's client.
fn own<P: Provider>(kind: &record::Kind) -> &P::Kind {
    P::kind(kind).expect("a kind reaches its own provider's client")
}

impl<P: Provider> DynProvider for P {
    fn read<'a>(&'a self, scope: &'a [&'a record::Kind]) -> LocalBoxFuture<'a, Call<Vec<Listed>>> {
        Box::pin(async move {
            let scope: Vec<&P::Kind> = scope.iter().filter_map(|kind| P::kind(kind)).collect();
            Provider::read(self, &scope).await
        })
    }

    fn update<'a>(
        &'a self,
        cx: &'a mut Context<'_>,
        kind: &'a record::Kind,
        id: &'a str,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Call<Done>> {
        Box::pin(Provider::update(self, cx, own::<P>(kind), id, fields))
    }

    fn mark<'a>(
        &'a self,
        cx: &'a mut Context<'_>,
        kind: &'a record::Kind,
        id: &'a str,
    ) -> LocalBoxFuture<'a, Call<Done>> {
        Box::pin(Provider::mark(self, cx, own::<P>(kind), id))
    }

    fn delete<'a>(
        &'a self,
        cx: &'a mut Context<'_>,
        kind: &'a record::Kind,
        id: &'a str,
    ) -> LocalBoxFuture<'a, Call<Done>> {
        Box::pin(Provider::delete(self, cx, own::<P>(kind), id))
    }

    fn replace<'a>(
        &'a self,
        cx: &'a mut Context<'_, ()>,
        kind: &'a record::Kind,
        id: Option<&'a str>,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Made> {
        Box::pin(Provider::replace(self, cx, own::<P>(kind), id, fields))
    }

    fn sweep(&self) -> LocalBoxFuture<'_, Call<Vec<String>>> {
        Box::pin(Provider::sweep(self))
    }

    fn serial_output<'a>(
        &'a self,
        kind: &'a record::Kind,
        fields: &'a Fields<Json>,
    ) -> LocalBoxFuture<'a, Call<String>> {
        Box::pin(Provider::serial_output(self, own::<P>(kind), fields))
    }
}

/// A context for a provider's calls in tests.
#[cfg(test)]
pub(crate) mod testing {
    use futures_util::future::LocalBoxFuture;
    use log::Offset;

    use super::{Context, Journal};
    use crate::error::Result;
    use crate::pass::Event;
    use crate::record::{Kind, Provision, Resource};
    use crate::resend;

    /// A journal that takes each record at offset 1 and holds nothing.
    struct Discard;

    impl Journal for Discard {
        fn append<'a>(&'a mut self, _: &'a Provision) -> LocalBoxFuture<'a, Result<Offset>> {
            Box::pin(async { Ok(Offset::from(1)) })
        }

        fn report(&mut self, _: Event) {}

        fn leave(&mut self, _: String) {}
    }

    /// Returns the context of one call under the record at offset 1, of a resource the
    /// provider's own tests do not read.
    pub(crate) fn context() -> Context<'static> {
        let resource = Box::leak(Box::new(Resource {
            account: String::from("test"),
            kind: Kind::Resend(resend::Kind::Domain),
        }));
        Context {
            offset: Offset::from(1),
            resource,
            held: None,
            host: None,
            image: None,
            journal: Box::leak(Box::new(Discard)),
        }
    }
}
