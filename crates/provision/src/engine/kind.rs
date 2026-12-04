//! [`Provider`] and [`Kind`]: what a provider module implements.

use std::fmt;
use std::time::Duration;

use serde::Serialize;

use super::accounts::Accounts;
use super::observed::{Address, Observed};
use super::registry::Kinds;
use crate::http::{Call, Failure};
use crate::locket::Locket;

/// How long one call of a kind has to finish, unless the kind states another.
pub(crate) const LIMIT: Duration = Duration::from_secs(300);

/// A provider: the company whose API holds the owner's accounts.
pub trait Provider: Sized + 'static {
    /// The provider's name: its directory under `accounts/`.
    const NAME: &'static str;

    /// An account's file, `accounts/<provider>/<account>.toml`, as its provider reads it.
    type Account: 'static;

    /// An account's access to the provider, opened with its token, borrowing for `'a`.
    type Client<'a>;

    /// Returns the kinds the provider holds.
    fn kinds() -> Kinds<Self>;

    /// Drops what `client` kept of the account's last read, before an observe lists its kinds.
    fn reread(_client: &Self::Client<'_>) {}
}

/// The client of the provider of kind `K`.
pub type Client<'a, K> = <<K as Kind>::Provider as Provider>::Client<'a>;

/// The objects of kind `K` a declaration states, by key, each known now or after another object.
pub type Declared<K> = Vec<(<K as Kind>::Key, Known<<K as Kind>::State>)>;

/// A kind of object a provider's account holds.
#[allow(async_fn_in_trait)]
pub trait Kind: Sized + Clone + fmt::Debug + 'static {
    /// The provider that holds objects of the kind.
    type Provider: Provider;

    /// What tells an object from its siblings.
    type Key: Ord + Clone + fmt::Display + fmt::Debug;

    /// The object's fields: normalised when parsed, so equal states agree.
    type State: Clone + PartialEq + Serialize + fmt::Debug;

    /// The kind's name, as an address writes it.
    const NAME: &'static str;

    /// The names of the kinds this one is created after and deleted before.
    const AFTER: &[&'static str] = &[];

    /// What is done with a held object the declaration does not state.
    const UNDECLARED: Undeclared<Self::State> = Undeclared::Delete;

    /// How long one call of the kind has to finish.
    const LIMIT: Duration = LIMIT;

    /// Returns the objects the declaration states, by key, each with its state or the object it
    /// waits on. None.
    ///
    /// # Errors
    ///
    /// [`Refused`] if the declaration states what the provider cannot hold.
    fn desired(_cx: &Context<'_, Self::Provider>) -> Result<Declared<Self>, Refused> {
        Ok(Vec::new())
    }

    /// Returns what the plan notes of the declaration in `cx`, such as what another account
    /// leaves unmet. None.
    fn notes(_cx: &Context<'_, Self::Provider>) -> Vec<String> {
        Vec::new()
    }

    /// Returns whether a change of `held` to `desired` needs a new object.
    fn replaces(_held: &Self::State, _desired: &Self::State) -> bool {
        false
    }

    /// Returns what a change of `held` at `key` to `desired`, or its deletion with `None`, does
    /// beyond setting its fields. None.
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
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Self::Key, Known<Self::State>)],
    ) -> Call<Listing<Self>>;

    /// Keys `held` against `declared`, the kind's whole declaration as the plan reads it: an
    /// object the declaration states by another key than its listed one takes that key, so it is
    /// changed rather than replaced. Keys stay unique. None is rekeyed.
    fn matched(_held: &mut [Held<Self>], _declared: &[(Self::Key, Known<Self::State>)]) {}

    /// Creates the object `key` as `desired`, and returns it as the provider then holds it.
    /// Refused.
    async fn create(
        _c: &Client<'_, Self>,
        _key: &Self::Key,
        _desired: &Self::State,
    ) -> Call<Held<Self>> {
        Err(unsupported::<Self>("created"))
    }

    /// Sets `held` to `desired`, and returns it as the provider then holds it. Refused.
    async fn update(
        _c: &Client<'_, Self>,
        _held: &Held<Self>,
        _desired: &Self::State,
    ) -> Call<Held<Self>> {
        Err(unsupported::<Self>("set in place"))
    }

    /// Deletes `held`. Refused.
    async fn delete(_c: &Client<'_, Self>, _held: &Held<Self>) -> Call<()> {
        Err(unsupported::<Self>("deleted"))
    }
}

/// Returns the failure of a call kind `K` does not make.
fn unsupported<K: Kind>(verb: &str) -> Failure {
    Failure::Refused(format!("a `{}` is not {verb}", K::NAME))
}

/// What is done with a held object the declaration does not state.
#[derive(Debug)]
pub enum Undeclared<S> {
    /// Deleted.
    Delete,
    /// Updated to the state the function returns, unless already in it.
    Retire(fn(&S) -> S),
    /// Noted and never removed.
    Keep,
}

/// A declared object's state, or the object it waits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Known<S> {
    /// The state, wholly known.
    Now(S),
    /// Known once the object at the address exists: [`Pending`](super::Change::Pending).
    After(Address),
}

/// An object as the provider holds it.
#[derive(Debug, Clone)]
pub struct Held<K: Kind> {
    /// What tells it from its siblings.
    pub key: K::Key,
    /// The provider's id of it.
    pub id: String,
    /// Its state.
    pub state: K::State,
}

/// What one list of a kind returns.
#[derive(Debug)]
pub struct Listing<K: Kind> {
    /// The objects the locket may act on.
    pub held: Vec<Held<K>>,
    /// What the provider says of the account or of objects the locket leaves alone.
    pub notes: Vec<String>,
    /// The objects that failed to read, or cannot be made, each failed by the plan.
    pub failed: Vec<(K::Key, Failure)>,
}

impl<K: Kind> Default for Listing<K> {
    fn default() -> Self {
        Listing {
            held: Vec::new(),
            notes: Vec::new(),
            failed: Vec::new(),
        }
    }
}

/// What [`Kind::desired`] reads.
pub struct Context<'a, P: Provider> {
    /// The account's name.
    pub account: &'a str,
    /// The account's file.
    pub file: &'a P::Account,
    /// The accounts, which hold the locket and every account's file.
    pub accounts: &'a Accounts<'a>,
    /// What the accounts held when the plan was made.
    pub observed: &'a Observed,
}

impl<'a, P: Provider> Context<'a, P> {
    /// Returns the locket whose hosts declare objects of the accounts.
    ///
    /// # Errors
    ///
    /// [`Refused`] when the locket's hosts did not evaluate.
    pub fn locket(&self) -> Result<&'a Locket, Refused> {
        self.accounts
            .locket()
            .ok_or_else(|| Refused::new("the locket's hosts are not evaluated"))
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
pub struct Refused(#[source] pub Box<dyn std::error::Error + Send + Sync>);

impl Refused {
    /// Returns the refusal for `reason`.
    pub fn new(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Refused(reason.into())
    }
}
