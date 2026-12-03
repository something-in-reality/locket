//! [`Provider`] and [`Kind`]: what a provider module implements.

use std::fmt;
use std::time::Duration;

use serde::Serialize;

use super::accounts::Accounts;
use super::observed::{Address, Observed};
use super::registry::Kinds;
use crate::http::{Call, Failure};
use crate::locket::Locket;

/// How long an account's list, and one change of a kind that states no other limit, has to
/// finish: longer than a request waits out its rate limits
/// ([`http::LIMITED`](crate::http::LIMITED)).
pub(crate) const LIMIT: Duration = Duration::from_secs(300);

/// A provider: the company whose API holds the owner's accounts.
pub trait Provider: Sized + 'static {
    /// The provider's name: its directory under `accounts/`.
    const NAME: &'static str;

    /// An account's file, `accounts/<provider>/<account>.toml`, as its provider reads it.
    type Account: 'static;

    /// An account's access to the provider, opened by the caller with its token: what the calls
    /// are made through, and what they may borrow for `'a`.
    type Client<'a>;

    /// Returns the kinds the provider holds.
    fn kinds() -> Kinds<Self>;

    /// Drops what `client` kept of the account's last read: an observe calls it before it lists
    /// the account's kinds, so what several kinds' lists read is read once per observe.
    fn reread(_client: &Self::Client<'_>) {}
}

/// The client of the provider of kind `K`.
pub type Client<'a, K> = <<K as Kind>::Provider as Provider>::Client<'a>;

/// The objects of kind `K` a declaration states, by key, each known now or after another object.
pub type Declared<K> = Vec<(<K as Kind>::Key, Known<<K as Kind>::State>)>;

/// A kind of object a provider's account holds.
#[allow(async_fn_in_trait)]
pub trait Kind: Sized + 'static {
    /// The provider that holds objects of the kind.
    type Provider: Provider;

    /// What tells an object from its siblings.
    type Key: Ord + Clone + fmt::Display;

    /// The object's fields: normalised when parsed, so equal states agree.
    type State: Clone + PartialEq + Serialize;

    /// The kind's name, as an address writes it.
    const NAME: &'static str;

    /// The names of the kinds this one is created after and deleted before.
    const AFTER: &[&'static str] = &[];

    /// What is done with a held object the declaration does not state.
    const UNDECLARED: Undeclared<Self::State> = Undeclared::Delete;

    /// How long one call of the kind has to finish.
    const LIMIT: Duration = LIMIT;

    /// Returns the objects the account's file states, by key, and for each its state, or the
    /// object whose creation its state waits on.
    ///
    /// # Errors
    ///
    /// [`Refused`] if the file states what the provider cannot hold.
    fn desired(cx: &Context<'_, Self::Provider>) -> Result<Declared<Self>, Refused>;

    /// Returns what the plan notes of the declaration of the account in `cx`: a declaration it
    /// holds that another account leaves unmet. None.
    fn notes(_cx: &Context<'_, Self::Provider>) -> Vec<String> {
        Vec::new()
    }

    /// Returns whether a change of `held` to `desired` needs a new object.
    fn replaces(_held: &Self::State, _desired: &Self::State) -> bool {
        false
    }

    /// Returns what a change of `held`, the object at `key`, does beyond setting its fields, as
    /// the plan prints it: to `desired`, or its deletion where `desired` is `None`. None.
    fn effect(
        _key: &Self::Key,
        _held: &Self::State,
        _desired: Option<&Self::State>,
    ) -> Option<&'static str> {
        None
    }

    /// Lists the objects of the kind the account holds and the locket may act on, with notes of
    /// what the provider says of the rest, and the objects that fail to read. `declared` holds
    /// what the declaration states, by key, as [`Kind::desired`] returns it before the kind is
    /// read: what a kind whose provider lists too widely to read whole reads by, and what a
    /// field the provider's answer lacks is noted against.
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Self::Key, Known<Self::State>)],
    ) -> Call<Listing<Self>>;

    /// Creates the object `key` as `desired`, and returns it as the provider then holds it.
    async fn create(
        c: &Client<'_, Self>,
        key: &Self::Key,
        desired: &Self::State,
    ) -> Call<Held<Self>>;

    /// Sets `held` to `desired`, and returns it as the provider then holds it.
    async fn update(
        c: &Client<'_, Self>,
        held: &Held<Self>,
        desired: &Self::State,
    ) -> Call<Held<Self>>;

    /// Deletes `held`.
    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()>;
}

/// What is done with a held object the declaration does not state.
#[derive(Debug)]
pub enum Undeclared<S> {
    /// Deleted.
    Delete,
    /// Updated to the state the function returns: a repository archived, a pool disabled. An
    /// object already in that state is left.
    Retire(fn(&S) -> S),
    /// Noted and never removed.
    Keep,
}

impl<S> Clone for Undeclared<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Undeclared<S> {}

/// A declared object's state, or the object it waits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Known<S> {
    /// The state, wholly known.
    Now(S),
    /// Known once the object at the address exists: a plan states it
    /// [`Pending`](super::Change::Pending), and the apply makes it after.
    After(Address),
}

/// An object as the provider holds it.
pub struct Held<K: Kind> {
    /// What tells it from its siblings.
    pub key: K::Key,
    /// The provider's id of it.
    pub id: String,
    /// Its state.
    pub state: K::State,
}

impl<K: Kind> Clone for Held<K> {
    fn clone(&self) -> Self {
        Held {
            key: self.key.clone(),
            id: self.id.clone(),
            state: self.state.clone(),
        }
    }
}

impl<K: Kind> fmt::Debug for Held<K>
where
    K::Key: fmt::Debug,
    K::State: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Held")
            .field("key", &self.key)
            .field("id", &self.id)
            .field("state", &self.state)
            .finish()
    }
}

/// What one list of a kind returns.
pub struct Listing<K: Kind> {
    /// The objects the locket may act on.
    pub held: Vec<Held<K>>,
    /// What the provider says of the account or of objects the locket leaves alone.
    pub notes: Vec<String>,
    /// The objects that failed to read, or that cannot be made: the plan fails each, and its
    /// account makes no change.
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

impl<K: Kind> fmt::Debug for Listing<K>
where
    K::Key: fmt::Debug,
    K::State: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listing")
            .field("held", &self.held)
            .field("notes", &self.notes)
            .field("failed", &self.failed)
            .finish()
    }
}

/// What [`Kind::desired`] reads: the account, its file, the locket, every other account's file,
/// and what the accounts hold.
pub struct Context<'a, P: Provider> {
    /// The account's name.
    pub account: &'a str,
    /// The account's file.
    pub file: &'a P::Account,
    /// The accounts, which hold the locket and every account's file.
    pub accounts: &'a Accounts<'a>,
    /// What the accounts held when the plan was made: an object another kind's state waits on is
    /// read here.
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
            .ok_or_else(|| Refused::new(Unevaluated))
    }

    /// Returns each account of provider `Q`, by name, with its file.
    pub fn files<Q: Provider>(&self) -> impl Iterator<Item = (&'a str, &'a Q::Account)> {
        self.accounts.files::<Q>()
    }
}

/// The locket's hosts did not evaluate, so what they declare is unknown.
#[derive(Debug, thiserror::Error)]
#[error("the locket's hosts are not evaluated")]
struct Unevaluated;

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
