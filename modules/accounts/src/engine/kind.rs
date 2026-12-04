//! [`Provider`] and [`Kind`]: what a provider module implements.

use std::fmt;
use std::time::Duration;

use provider::Action;
use serde::Serialize;

use super::accounts::Accounts;
use super::observed::{Address, Observed};
use super::registry::Kinds;
use crate::http::{Call, Failure, Refusal};
use crate::locket::Locket;

/// How long one call of a kind has to finish, unless the kind states another.
pub(crate) const LIMIT: Duration = Duration::from_secs(300);

/// A provider: the company whose API holds the owner's accounts.
pub(crate) trait Provider: Sized + Send + Sync + 'static {
    /// The provider's name: its directory under `accounts/`.
    const NAME: &'static str;

    /// The most changes of one account made at once: 1 where the provider asks for requests in
    /// series.
    const WIDTH: usize;

    /// An account's file, `accounts/<provider>/<account>.toml`, as its provider reads it.
    type Account: Send + Sync + 'static;

    /// An account's access to the provider, opened with its token, borrowing for `'a`.
    type Client<'a>: Send + Sync;

    /// Returns the kinds the provider holds.
    fn kinds() -> Kinds<Self>;

    /// Drops what `client` kept of the account's last read, before an observe lists its kinds.
    fn reread(_client: &Self::Client<'_>) {}
}

/// The client of the provider of kind `K`.
pub(crate) type Client<'a, K> = <<K as Kind>::Provider as Provider>::Client<'a>;

/// The objects of kind `K` a declaration states, by key, each known now or after another object.
pub(crate) type Declared<K> = Vec<(<K as Kind>::Key, Known<<K as Kind>::State>)>;

/// A kind of object a provider's account holds.
///
/// Its calls return futures that are `Send`, which an implementation writes as `async fn`.
pub(crate) trait Kind: Sized + Clone + fmt::Debug + Send + Sync + 'static {
    /// The provider that holds objects of the kind.
    type Provider: Provider;

    /// What tells an object from its siblings.
    type Key: Ord + Clone + fmt::Display + fmt::Debug + Send + Sync;

    /// The object's fields: normalised when parsed, so equal states agree.
    type State: Clone + PartialEq + Serialize + fmt::Debug + Send + Sync;

    /// The kind's name, as an address writes it.
    const NAME: &'static str;

    /// The names of the kinds this one is created after and deleted before.
    const AFTER: &[&'static str] = &[];

    /// What is done with a held object the declaration does not state.
    const UNDECLARED: Undeclared<Self::State> = Undeclared::Delete;

    /// How long one call of the kind has to finish.
    const LIMIT: Duration = LIMIT;

    /// Whether a replacement makes the object again once it is deleted; a kind whose objects a
    /// driver makes deletes it alone, and the driver makes it again.
    const RECREATES: bool = true;

    /// Returns the objects the declaration states, by key, each with its state or the object it
    /// waits on. By default, none.
    ///
    /// # Errors
    ///
    /// [`Refused`] if the declaration states what the provider cannot hold.
    fn desired(_cx: &Context<'_, Self::Provider>) -> Result<Declared<Self>, Refused> {
        Ok(Vec::new())
    }

    /// Returns what the plan notes of the declaration in `cx`, such as what another account
    /// leaves unmet. By default, nothing.
    fn notes(_cx: &Context<'_, Self::Provider>) -> Vec<String> {
        Vec::new()
    }

    /// Returns whether a change of `held` to `desired` needs a new object.
    fn replaces(_held: &Self::State, _desired: &Self::State) -> bool {
        false
    }

    /// Returns what a change of `held` at `key` to `desired`, or its deletion with `None`, does
    /// beyond setting its fields. By default, nothing.
    fn effect(
        _key: &Self::Key,
        _held: &Self::State,
        _desired: Option<&Self::State>,
    ) -> Option<&'static str> {
        None
    }

    /// Lists the objects of the kind the account holds and the locket may act on, with notes of
    /// the rest and the objects that fail to read, each keyed by what the account alone shows.
    /// `declared` is what [`Kind::desired`] returns before the kind is read, with no other account
    /// read: it decides what to read, never a key ([`Kind::matched`]).
    fn list(
        c: &Client<'_, Self>,
        declared: &[(Self::Key, Known<Self::State>)],
    ) -> impl Future<Output = Call<Listing<Self>>> + Send;

    /// Keys `held` against `declared`, the kind's whole declaration as the plan reads it: an
    /// object the declaration states by another key than its listed one takes that key, so it is
    /// changed in place. Keys stay unique. By default, none is rekeyed.
    fn matched(_held: &mut [Held<Self>], _declared: &[(Self::Key, Known<Self::State>)]) {}

    /// Creates the object `key` as `desired`, and returns it as the provider then holds it. By
    /// default, refused.
    fn create(
        _c: &Client<'_, Self>,
        _key: &Self::Key,
        _desired: &Self::State,
    ) -> impl Future<Output = Call<Held<Self>>> + Send {
        async { Err(unsupported::<Self>(Action::Create)) }
    }

    /// Sets `held` to `desired`, and returns it as the provider then holds it. By default,
    /// refused.
    fn update(
        _c: &Client<'_, Self>,
        _held: &Held<Self>,
        _desired: &Self::State,
    ) -> impl Future<Output = Call<Held<Self>>> + Send {
        async { Err(unsupported::<Self>(Action::Update)) }
    }

    /// Deletes `held`. By default, refused.
    fn delete(_c: &Client<'_, Self>, _held: &Held<Self>) -> impl Future<Output = Call<()>> + Send {
        async { Err(unsupported::<Self>(Action::Delete)) }
    }
}

/// Returns the failure of a call kind `K` does not make.
fn unsupported<K: Kind>(action: Action) -> Failure {
    Failure::Refused(Refusal::Unsupported {
        kind: K::NAME,
        action,
    })
}

/// What is done with a held object the declaration does not state.
#[derive(Debug)]
pub(crate) enum Undeclared<S> {
    /// Deleted.
    Delete,
    /// Updated to the state the function returns, unless already in it.
    Retire(fn(&S) -> S),
    /// Noted and never removed.
    Keep,
}

/// A declared object's state, or the object it waits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Known<S> {
    /// The state, wholly known.
    Now(S),
    /// Known once the object at the address exists: [`Pending`](super::Change::Pending).
    After(Address),
}

/// An object as the provider holds it.
#[derive(Debug, Clone)]
pub(crate) struct Held<K: Kind> {
    /// What tells it from its siblings.
    pub(crate) key: K::Key,
    /// The provider's id of it.
    pub(crate) id: String,
    /// Its state.
    pub(crate) state: K::State,
}

/// What one list of a kind returns.
#[derive(Debug)]
pub(crate) struct Listing<K: Kind> {
    /// The objects the locket may act on.
    pub(crate) held: Vec<Held<K>>,
    /// What the provider says of the account or of objects the locket leaves alone.
    pub(crate) notes: Vec<String>,
    /// The objects that failed to read, or cannot be made, each failed by the plan.
    pub(crate) failed: Vec<(K::Key, Failure)>,
    /// The objects another locket marks, by the key they would have as this locket's, each with
    /// that locket's id: one the declaration states is refused, and none is changed or deleted.
    pub(crate) foreign: Vec<(K::Key, String)>,
}

impl<K: Kind> Default for Listing<K> {
    fn default() -> Self {
        Listing {
            held: Vec::new(),
            notes: Vec::new(),
            failed: Vec::new(),
            foreign: Vec::new(),
        }
    }
}

/// What [`Kind::desired`] reads.
pub(crate) struct Context<'a, P: Provider> {
    /// The account's name.
    pub(crate) account: &'a str,
    /// The account's file.
    pub(crate) file: &'a P::Account,
    /// The accounts, which hold the locket and every account's file.
    pub(crate) accounts: &'a Accounts<'a>,
    /// What the accounts held when the plan was made.
    pub(crate) observed: &'a Observed,
}

impl<'a, P: Provider> Context<'a, P> {
    /// Returns what the locket requires, mapped onto the accounts.
    pub(crate) fn locket(&self) -> &'a Locket {
        self.accounts.locket()
    }
}

impl<P: Provider> fmt::Debug for Context<'_, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("provider", &P::NAME)
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

/// A file states what its provider cannot hold.
#[derive(Debug, thiserror::Error)]
#[error("the declaration is refused")]
pub(crate) struct Refused(#[source] pub Box<dyn std::error::Error + Send + Sync>);

impl Refused {
    /// Returns the refusal for `reason`.
    pub(crate) fn new(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Refused(reason.into())
    }
}
