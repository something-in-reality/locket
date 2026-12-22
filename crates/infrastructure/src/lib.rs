//! Code shared by locket's providers, which keep a vendor's account in the configured state by
//! planning changes and then applying them.
//!
//! A provider exports a resource interface for a vendor's accounts. Each thing in an account has
//! a [`Kind`]. The kind lists the things in the account, each as a [`Found`] with whether the
//! locket owns it, and creates, updates and deletes them. [`plan`] reads the account and returns
//! the changes needed to reach the configured state, without changing anything. The changes are
//! the `diff` of the configured things and the things the locket owns, each as a [`Resource`]
//! that a plan displays. Planning is refused ([`Error::Unowned`]) if the account contains a
//! thing with a configured name that the locket does not own. [`apply`] plans again and applies
//! the one consented change if the new plan still contains it, and completes it where an earlier
//! attempt applied it, or part of it, before its answer was lost ([`apply`]). A change that
//! creates a thing
//! creates it from the [`Kind::Content`] carried by the request; [`change`] applies a change for
//! a request that carries none, and rejects one that creates a thing. Each change also receives
//! what that plan's listing read besides the things ([`Kind::Listed`]), so it acts on the
//! account as planned.
//!
//! A provider marks the things it creates as owned by the locket with a label or description
//! that contains [`owner`], `locket <id>` with the locket's id in z-base-32. [`is_owner`]
//! distinguishes this locket's owner text, alone or followed by more text, from another's.
//! A machine's settings are the JSON of the vendor's options: [`settings`] parses them as the
//! vendor's type, and [`written`] serializes that type back to JSON.
//!
//! A provider sends requests to a vendor's API through [`http`], with a bearer token and JSON
//! bodies; a request the vendor refused without acting on it is sent again after the vendor's
//! `Retry-After` or a backoff. Each failure is an [`Error`], transient or not.
//! [`disk`] is a new machine's disk: its platform's image with its host's credential.

use locket::key;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::{Change, Outcome, Resource, Update};
use locket::schema::setting::{LOCKET_ID, TOKEN};
use locket::schema::{self, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub use crate::error::Error;

pub mod disk;
mod error;
pub mod http;

/// The text an owner starts with, before the locket's id.
const OWNER: &str = "locket ";

/// A kind of thing in a vendor's account, which a provider creates, updates and deletes.
///
/// A thing is identified by the kind and name of its [`Resource`], and also by its state where
/// things of the kind share names ([`Kind::SHARED_NAMES`]). An existing thing matches the
/// configured thing of the same name if their resource states are equal after the existing one
/// is converted to the configured form ([`Kind::as_configured`]). A configured thing is one the
/// account may contain ([`Kind::Configured`]); an existing thing may be more, such as what
/// remains of one that a failed change left behind ([`Kind::Existing`]).
#[expect(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Kind {
    /// Whether several things of this kind share a name and are told apart by their states, as
    /// the DNS records of one name and type are, one for each value. A thing of such a kind is
    /// identified by its whole resource. A thing of any other kind is identified by its kind and
    /// name, and a new state is a change of that thing. The default is `false`.
    const SHARED_NAMES: bool = false;

    /// The account, as a single request accesses it.
    type Account;

    /// A thing of this kind as the locket configures it, which a change creates or changes a
    /// thing to. It is shown as the existing thing it becomes.
    type Configured: Clone + Into<Self::Existing>;

    /// A thing of this kind as it exists in the account, which a change changes or deletes.
    type Existing: Clone;

    /// The input a thing is created from besides its state, such as a machine's image and its
    /// host's credential. The request that creates the thing carries it, and [`Kind::create`] and
    /// [`Kind::replace`] take it. It is `()` for a kind created from its state alone.
    type Content;

    /// What [`Kind::list`] read of the account besides its things, such as the vendor's ids of
    /// them. Each change of the plan receives it. It is `()` for a kind whose changes need
    /// nothing more.
    type Listed;

    /// Returns `thing` as a plan displays it, with its kind, name and state.
    fn resource(thing: &Self::Existing) -> Resource;

    /// Returns `existing` in the form used by `configured`, the configured thing of the same
    /// name. The default returns `existing` unchanged.
    fn as_configured(existing: &Self::Existing, _configured: &Self::Configured) -> Self::Existing {
        existing.clone()
    }

    /// Returns whether changing `from` to `to` recreates the thing. The default returns `false`.
    ///
    /// # Errors
    ///
    /// [`Reject`] if the kind cannot change `from` to `to` at all, such as a disk that would
    /// shrink. A plan that contains the change is refused before anything changes.
    ///
    /// [`Reject`]: locket::schema::Error::Reject
    fn replaces(_from: &Self::Existing, _to: &Self::Configured) -> Result<bool> {
        Ok(false)
    }

    /// Lists the things of this kind in `account` that `configured` may name or that the locket
    /// created, each with whether it carries the locket's owner text, and what the changes need
    /// of the listing.
    ///
    /// # Errors
    ///
    /// [`Reject`] if `configured` is not a thing the account can contain, or the account rejects
    /// the read; [`Retry`] if the account cannot respond now.
    ///
    /// [`Reject`]: locket::schema::Error::Reject
    /// [`Retry`]: locket::schema::Error::Retry
    async fn list(
        account: &Self::Account,
        configured: &[Self::Configured],
    ) -> Result<(Vec<Found<Self::Existing>>, Self::Listed)>;

    /// Creates `thing` from `content`.
    ///
    /// # Errors
    ///
    /// [`Reject`] if the account rejects it, and [`Retry`] if the account cannot respond now.
    ///
    /// [`Reject`]: locket::schema::Error::Reject
    /// [`Retry`]: locket::schema::Error::Retry
    async fn create(
        account: &Self::Account,
        listed: &Self::Listed,
        thing: &Self::Configured,
        content: Self::Content,
    ) -> Result<()>;

    /// Changes `from`, as it exists in the account, to `to`.
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn update(
        account: &Self::Account,
        listed: &Self::Listed,
        from: &Self::Existing,
        to: &Self::Configured,
    ) -> Result<()>;

    /// Deletes `from` and creates `to` from `content`. The default calls [`Kind::delete`] and
    /// then [`Kind::create`].
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn replace(
        account: &Self::Account,
        listed: &Self::Listed,
        from: &Self::Existing,
        to: &Self::Configured,
        content: Self::Content,
    ) -> Result<()> {
        Self::delete(account, listed, from).await?;
        Self::create(account, listed, to, content).await
    }

    /// Deletes `thing`.
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn delete(
        account: &Self::Account,
        listed: &Self::Listed,
        thing: &Self::Existing,
    ) -> Result<()>;
}

/// A thing that exists in an account, and whether the locket owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found<T> {
    /// The thing.
    pub thing: T,
    /// Whether it carries the locket's owner text.
    pub owned: bool,
}

impl<T> Found<T> {
    /// Returns `thing`, owned by the locket.
    pub fn owned(thing: T) -> Found<T> {
        Found { thing, owned: true }
    }

    /// Returns the thing as `f` converts it, owned as it is.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Found<U> {
        Found {
            thing: f(self.thing),
            owned: self.owned,
        }
    }
}

/// The configured and existing things a plan of things of kind `K` compares, each with its
/// resource, and the plan's changes.
struct Planned<K: Kind> {
    configured: Vec<(Resource, K::Configured)>,
    existing: Vec<(Resource, K::Existing)>,
    changes: Vec<Change>,
}

/// Returns the changes that turn an account whose resources owned by the locket are `existing` into
/// one whose resources are `configured`.
///
/// A resource is identified by its kind and name. An existing resource with the name of a
/// declared one is updated to it, unless their states are equal, and an existing resource whose
/// name is not declared is deleted. Each declared resource is first paired with an existing
/// resource of the same name and state, so among several resources with the same name, only
/// those that differ change. The changes follow the order of `configured`, then of `existing`.
fn diff(configured: Vec<Resource>, existing: Vec<Resource>) -> Vec<Change> {
    let mut existing: Vec<Option<Resource>> = existing.into_iter().map(Some).collect();
    let mut unpaired = Vec::new();
    for configured in configured {
        let agreeing = existing.iter_mut().find(|existing| {
            existing
                .as_ref()
                .is_some_and(|existing| *existing == configured)
        });
        match agreeing {
            Some(existing) => *existing = None,
            None => unpaired.push(configured),
        }
    }
    let mut changes = Vec::new();
    for to in unpaired {
        let from = existing
            .iter_mut()
            .find(|existing| {
                existing
                    .as_ref()
                    .is_some_and(|existing| named(existing, &to))
            })
            .and_then(Option::take);
        changes.push(match from {
            Some(from) => Change::Update(Update { from, to }),
            None => Change::Create(to),
        });
    }
    changes.extend(existing.into_iter().flatten().map(Change::Delete));
    changes
}

/// Returns whether `a` and `b` identify the same thing, that is, whether their kinds and names
/// are equal.
fn named(a: &Resource, b: &Resource) -> bool {
    a.kind == b.kind && a.name == b.name
}

/// Returns the thing in `things` whose resource is `resource`.
///
/// # Panics
///
/// Panics if no thing has the resource. A plan's changes name only the things it compares.
fn thing<'t, T>(things: &'t [(Resource, T)], resource: &Resource) -> &'t T {
    let found = things.iter().find(|(shown, _)| shown == resource);
    let (_, thing) = found.expect("a plan's change names a thing the plan compares");
    thing
}

/// Returns the plan for `configured` in `account`, with the things it compares, and what the
/// changes need of the listing.
async fn planned<K: Kind>(
    account: &K::Account,
    configured: &[K::Configured],
) -> Result<(Planned<K>, K::Listed)> {
    let (existing, listed) = K::list(account, configured).await?;
    Ok((paired::<K>(configured, existing)?, listed))
}

/// Returns the plan for `configured` in an account that contains `listed`, with the things it
/// compares.
///
/// # Errors
///
/// Returns [`Error::Unowned`] for a configured name that `listed` contains unowned, and the
/// error of [`Kind::replaces`] for an update the kind cannot make.
fn paired<K: Kind>(
    configured: &[K::Configured],
    listed: Vec<Found<K::Existing>>,
) -> Result<Planned<K>> {
    let configured: Vec<(Resource, K::Configured)> = configured
        .iter()
        .map(|thing| (K::resource(&thing.clone().into()), thing.clone()))
        .collect();
    let unowned = listed.iter().filter(|existing| !existing.owned);
    let unowned: Vec<Resource> = unowned
        .map(|existing| K::resource(&existing.thing))
        .collect();
    let taken = configured.iter().find_map(|(resource, _)| {
        let found = unowned.iter().find(|existing| named(existing, resource));
        found.map(|found| (resource, found))
    });
    if let Some((resource, found)) = taken {
        let unowned = Error::Unowned {
            kind: resource.kind.clone(),
            name: resource.name.clone(),
            found: found.state.clone(),
        };
        return Err(unowned.into());
    }
    let existing: Vec<(Resource, K::Existing)> = listed
        .into_iter()
        .filter(|existing| existing.owned)
        .map(|existing| {
            let shown = K::resource(&existing.thing);
            let of = configured
                .iter()
                .find(|(resource, _)| named(resource, &shown));
            let thing = match of {
                Some((_, configured)) => K::as_configured(&existing.thing, configured),
                None => existing.thing,
            };
            (K::resource(&thing), thing)
        })
        .collect();
    let changes = diff(
        configured
            .iter()
            .map(|(resource, _)| resource.clone())
            .collect(),
        existing
            .iter()
            .map(|(resource, _)| resource.clone())
            .collect(),
    );
    let mut replaced = Vec::with_capacity(changes.len());
    for change in changes {
        replaced.push(match change {
            Change::Update(update) => {
                let (from, to) = (
                    thing(&existing, &update.from),
                    thing(&configured, &update.to),
                );
                if K::replaces(from, to)? {
                    Change::Replace(update)
                } else {
                    Change::Update(update)
                }
            }
            change => change,
        });
    }
    Ok(Planned {
        configured,
        existing,
        changes: replaced,
    })
}

/// Returns the changes that bring the things of kind `K` in `account` to `configured`, computed
/// from the result of [`Kind::list`].
///
/// The changes are the `diff` of the configured things and the things the locket owns. Each
/// existing thing is first converted to the form of the configured thing of the same name, and
/// an update that the kind performs by recreating the thing becomes a replacement.
///
/// # Errors
///
/// [`Error::Unowned`] if the account contains a thing that the locket does not own with the
/// name of a configured thing, and the errors of [`Kind::list`] and [`Kind::replaces`].
pub async fn plan<K: Kind>(
    account: &K::Account,
    configured: &[K::Configured],
) -> Result<Vec<Change>> {
    let (planned, _) = planned::<K>(account, configured).await?;
    Ok(planned.changes)
}

/// Plans `configured` in `account` again and applies `consented` if the new plan contains it, and
/// returns the outcome. A creation or a replacement creates the thing from `content`.
///
/// An earlier attempt may have applied the change, or part of it, before its answer was lost. If
/// the new plan changes nothing of the thing that `consented` changes, the outcome is
/// [`Outcome::Applied`] and nothing is changed. If the new plan creates or updates the thing to the
/// state `consented` leads to, that change is applied instead. If the new plan changes the thing
/// otherwise, the outcome is [`Outcome::Left`] and nothing is changed. `content` is dropped unread
/// if the change creates nothing.
///
/// # Errors
///
/// [`Reject`] if planning or the change is rejected, and [`Retry`] if the account cannot
/// respond now.
///
/// [`Reject`]: locket::schema::Error::Reject
/// [`Retry`]: locket::schema::Error::Retry
pub async fn apply<K: Kind>(
    account: &K::Account,
    configured: &[K::Configured],
    consented: &Change,
    content: K::Content,
) -> Result<Outcome> {
    applied::<K>(account, configured, consented, Some(content)).await
}

/// Plans `configured` in `account` again and applies `consented` if the new plan contains it, and
/// returns the outcome, as [`apply`] does for a request that carries no content.
///
/// # Errors
///
/// [`Reject`] if `consented` is a creation or a replacement, which only a request that carries
/// content applies, and the errors of [`apply`].
///
/// [`Reject`]: locket::schema::Error::Reject
pub async fn change<K: Kind>(
    account: &K::Account,
    configured: &[K::Configured],
    consented: &Change,
) -> Result<Outcome> {
    applied::<K>(account, configured, consented, None).await
}

/// What an apply does with the consented change, by the new plan.
#[derive(Debug, PartialEq, Eq)]
enum Resumed<'c> {
    /// Applies this change: the consented one, or the one that completes it.
    Apply(&'c Change),
    /// Changes nothing: the account already holds what was consented.
    Held,
    /// Changes nothing: the account changed otherwise since the plan was approved.
    Left,
}

/// Returns what an apply of `consented`, a change of things of kind `K`, does where the new
/// plan's changes are `changes`.
///
/// It applies `consented` where the new plan contains it. Where the new plan changes nothing of
/// the consented thing, the account already holds what was consented, as after an earlier
/// attempt whose answer was lost. Where the new plan creates or updates the consented thing to
/// the state `consented` leads to, that change completes what an earlier attempt left part-done,
/// and is applied instead. Any other change of the thing means the account changed since the plan
/// was approved. A change of another thing of the same name, where things of `K` share names,
/// is no change of the consented thing.
fn resumed<'c, K: Kind>(changes: &'c [Change], consented: &'c Change) -> Resumed<'c> {
    if changes.contains(consented) {
        return Resumed::Apply(consented);
    }
    let thing = consented.resource();
    let deletes = matches!(consented, Change::Delete(_));
    let mut changing = changes.iter().filter(|change| touches::<K>(change, thing));
    match changing.next() {
        None => Resumed::Held,
        Some(change @ (Change::Create(to) | Change::Update(Update { to, .. })))
            if !deletes && to == thing =>
        {
            Resumed::Apply(change)
        }
        Some(_) => Resumed::Left,
    }
}

/// Returns whether `change` changes the thing of kind `K` whose resource is `thing`: creates or
/// deletes it, or changes it from or to that resource.
fn touches<K: Kind>(change: &Change, thing: &Resource) -> bool {
    let same = |resource: &Resource| {
        named(resource, thing) && (!K::SHARED_NAMES || resource.state == thing.state)
    };
    match change {
        Change::Create(resource) | Change::Delete(resource) => same(resource),
        Change::Update(Update { from, to }) | Change::Replace(Update { from, to }) => {
            same(from) || same(to)
        }
    }
}

/// Plans `configured` in `account` again and applies `consented`, or the change that completes it,
/// as [`resumed`] decides, and returns the outcome. A creation or a replacement creates the thing
/// from `content`, and is rejected without it.
async fn applied<K: Kind>(
    account: &K::Account,
    configured: &[K::Configured],
    consented: &Change,
    content: Option<K::Content>,
) -> Result<Outcome> {
    let (planned, listed) = planned::<K>(account, configured).await?;
    let consented = match resumed::<K>(&planned.changes, consented) {
        Resumed::Apply(change) => change,
        Resumed::Held => return Ok(Outcome::Applied),
        Resumed::Left => {
            let changed = "the account changed since the plan was approved";
            return Ok(Outcome::Left(changed.to_owned()));
        }
    };
    let content = || {
        let resource = consented.resource();
        let (kind, name) = (&resource.kind, &resource.name);
        let nothing = || format!("nothing to create {kind} `{name}` from");
        content.ok_or_else(|| schema::Error::Reject(nothing()))
    };
    let (existing, configured) = (&planned.existing, &planned.configured);
    match consented {
        Change::Create(resource) => {
            K::create(account, &listed, thing(configured, resource), content()?).await?;
        }
        Change::Update(Update { from, to }) => {
            let (from, to) = (thing(existing, from), thing(configured, to));
            K::update(account, &listed, from, to).await?;
        }
        Change::Replace(Update { from, to }) => {
            let (from, to) = (thing(existing, from), thing(configured, to));
            K::replace(account, &listed, from, to, content()?).await?;
        }
        Change::Delete(resource) => K::delete(account, &listed, thing(existing, resource)).await?,
    }
    Ok(Outcome::Applied)
}

/// Parses `settings`, the JSON of the settings of `what`, as the vendor's type `T`.
///
/// # Errors
///
/// Returns [`Error::Settings`] if the text is not JSON, has a field unknown to `T`, or has a value
/// that `T` does not parse.
///
/// # Examples
///
/// ```
/// #[derive(serde::Deserialize)]
/// #[serde(deny_unknown_fields)]
/// struct Settings {
///     zone: String,
/// }
///
/// let settings: Settings = infrastructure::settings("machine `forge`", r#"{"zone":"us-central1-a"}"#)?;
/// assert_eq!(settings.zone, "us-central1-a");
/// let refused = infrastructure::settings::<Settings>("machine `forge`", r#"{"zone":"a","cores":4}"#);
/// assert!(refused.is_err());
/// # Ok::<(), locket::schema::Error>(())
/// ```
pub fn settings<T: DeserializeOwned>(what: &str, settings: &str) -> Result<T, Error> {
    serde_json::from_str(settings).map_err(|source| Error::Settings {
        what: what.to_owned(),
        source,
    })
}

/// Returns `settings` in the form of a machine's `settings`: a JSON object of its fields, in
/// declaration order.
///
/// # Panics
///
/// Panics if `T` does not serialize as JSON. A vendor's settings always do.
pub fn written<T: Serialize>(settings: &T) -> String {
    serde_json::to_string(settings).expect("a vendor's settings serialize as JSON")
}

/// Returns the text that marks `locket` as the owner of the things a provider creates:
/// `locket <id>`, with the locket's id in z-base-32 ([`Id::to_z32`]).
///
/// # Examples
///
/// ```
/// use locket::schema::identity::{Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?).id();
/// let owner = infrastructure::owner(&locket);
/// assert_eq!(owner, format!("locket {}", locket.to_z32()));
/// assert!(infrastructure::is_owner(&owner, &locket));
/// # Ok::<(), locket::schema::identity::Error>(())
/// ```
pub fn owner(locket: &Id<Locket>) -> String {
    format!("{OWNER}{}", locket.to_z32())
}

/// Returns the text that marks a thing in a vendor's account as this locket's: [`owner`] of the
/// setting `locket-id`.
///
/// # Errors
///
/// Returns the error of the setting.
pub fn mark() -> Result<String> {
    Ok(owner(&locket::setting(LOCKET_ID)?))
}

/// Returns the token of the vendor's accounts, which the declaration seals to the vendor's component
/// as the item [`TOKEN`]. It is opened again for each use, so a newer declaration's is used at once.
///
/// # Errors
///
/// Returns the kernel's error, and [`schema::Error::Reject`] if the declaration seals no token, or one that
/// is not text.
pub async fn token() -> Result<String> {
    let token = key::open::open(TOKEN.to_owned()).await?;
    let token = token.ok_or_else(|| {
        schema::Error::Reject("the declaration has no token of the vendor's accounts".to_owned())
    })?;
    let token = String::from_utf8(token);
    let token =
        token.map_err(|_| schema::Error::Reject("the vendor's token is not text".to_owned()))?;
    Ok(token.trim().to_owned())
}

/// Returns whether `text` marks `locket` as the owner: `locket <id>`, alone or followed by a
/// space and further text, where the id in z-base-32 is the id of `locket`.
pub fn is_owner(text: &str, locket: &Id<Locket>) -> bool {
    let Some(owned) = text.strip_prefix(OWNER) else {
        return false;
    };
    let id = owned.split_once(' ').map_or(owned, |(id, _)| id);
    Id::<Locket>::from_z32(id).is_ok_and(|id| id == *locket)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::cell::RefCell;

    use locket::schema::identity::{Root, Seed};
    use locket::schema::provider::{Change, Outcome, Resource, Update};
    use locket::schema::{Error, Result};
    use proptest::collection::vec;
    use proptest::prelude::*;
    use proptest::sample::select;
    use serde::{Deserialize, Serialize};

    use super::{Found, Kind, apply, change, diff, is_owner, owner, paired, plan, written};

    /// Returns the changes that bring an account containing `listed` to `configured`.
    fn changes<K: Kind>(
        configured: &[K::Configured],
        listed: Vec<Found<K::Existing>>,
    ) -> Result<Vec<Change>> {
        Ok(paired::<K>(configured, listed)?.changes)
    }

    /// Returns the resource of kind `kind` named `name` with the state `state`.
    fn resource(kind: &str, name: &str, state: &str) -> Resource {
        Resource {
            kind: kind.into(),
            name: name.into(),
            state: state.into(),
        }
    }

    #[test]
    fn diff_creates_updates_and_deletes_by_kind_and_name() {
        let configured = vec![
            resource("setting", "ipv6", "on"),
            resource("setting", "ssl", "strict"),
        ];
        let existing = vec![
            resource("setting", "ssl", "full"),
            resource("record", "ipv6", "on"),
        ];
        let changes = [
            Change::Create(resource("setting", "ipv6", "on")),
            Change::Update(Update {
                from: resource("setting", "ssl", "full"),
                to: resource("setting", "ssl", "strict"),
            }),
            Change::Delete(resource("record", "ipv6", "on")),
        ];
        assert_eq!(diff(configured, existing), changes);
    }

    #[test]
    fn diff_changes_only_the_differing_of_one_name() {
        let record = |address: &str| resource("record", "example.org A", address);
        let configured = ["192.0.2.1", "192.0.2.2", "192.0.2.3"].map(record).to_vec();
        let existing = ["192.0.2.9", "192.0.2.2", "192.0.2.1"].map(record).to_vec();
        let update = Update {
            from: record("192.0.2.9"),
            to: record("192.0.2.3"),
        };
        assert_eq!(diff(configured, existing), [Change::Update(update)]);
    }

    /// An in-memory account: the things it contains, with whether the locket owns each, and the
    /// content each created thing was created from.
    #[derive(Default)]
    struct Memory {
        existing: RefCell<Vec<Found<Resource>>>,
        created_from: RefCell<Vec<&'static str>>,
    }

    /// Things stored as their resources, each created from a text, which share names where
    /// `SHARED` is true ([`Kind::SHARED_NAMES`]). Any change to a `machine` recreates it, and the
    /// account rejects creating a thing whose state is `refused`. An update changes the first
    /// owned thing equal to `from`, and a deletion removes it.
    struct Stored<const SHARED: bool>;

    /// Things that each have a name of their own.
    type Things = Stored<false>;

    /// Things that share names, told apart by their states, as DNS records are.
    type Records = Stored<true>;

    impl<const SHARED: bool> Kind for Stored<SHARED> {
        const SHARED_NAMES: bool = SHARED;

        type Account = Memory;
        type Configured = Resource;
        type Existing = Resource;
        type Content = &'static str;
        type Listed = ();

        fn resource(thing: &Resource) -> Resource {
            thing.clone()
        }

        fn replaces(from: &Resource, _: &Resource) -> Result<bool> {
            Ok(from.kind == "machine")
        }

        async fn list(account: &Memory, _: &[Resource]) -> Result<(Vec<Found<Resource>>, ())> {
            Ok((account.existing.borrow().clone(), ()))
        }

        async fn create(
            account: &Memory,
            (): &(),
            thing: &Resource,
            content: &'static str,
        ) -> Result<()> {
            if thing.state == "refused" {
                return Err(Error::Reject("refused".into()));
            }
            account
                .existing
                .borrow_mut()
                .push(Found::owned(thing.clone()));
            account.created_from.borrow_mut().push(content);
            Ok(())
        }

        async fn update(account: &Memory, (): &(), from: &Resource, to: &Resource) -> Result<()> {
            let mut existing = account.existing.borrow_mut();
            let found = existing
                .iter_mut()
                .find(|existing| existing.owned && existing.thing == *from);
            found.expect("a planned thing").thing = to.clone();
            Ok(())
        }

        async fn delete(account: &Memory, (): &(), thing: &Resource) -> Result<()> {
            let mut existing = account.existing.borrow_mut();
            let found = existing
                .iter()
                .position(|existing| existing.owned && existing.thing == *thing);
            existing.remove(found.expect("a planned thing"));
            Ok(())
        }
    }

    #[test]
    fn a_plan_refuses_a_configured_name_that_exists_unowned() {
        let setting = |state: &str| Resource {
            kind: "setting".into(),
            name: "ssl".into(),
            state: state.into(),
        };
        let existing = vec![Found {
            thing: setting("full"),
            owned: false,
        }];
        let planned = changes::<Things>(&[setting("strict")], existing);
        let unowned = super::Error::Unowned {
            kind: "setting".into(),
            name: "ssl".into(),
            found: "full".into(),
        };
        assert_eq!(planned, Err(unowned.into()));
    }

    #[test]
    fn a_plan_never_deletes_what_the_locket_does_not_own() {
        let setting = |name: &str| Resource {
            kind: "setting".into(),
            name: name.into(),
            state: "on".into(),
        };
        let unowned = Found {
            thing: setting("ipv6"),
            owned: false,
        };
        let existing = vec![unowned, Found::owned(setting("brotli"))];
        let planned = changes::<Things>(&[], existing);
        assert_eq!(planned, Ok(vec![Change::Delete(setting("brotli"))]));
    }

    #[test]
    fn an_update_that_recreates_the_thing_is_a_replace() {
        let thing = |kind: &str, state: &str| Resource {
            kind: kind.into(),
            name: "forge".into(),
            state: state.into(),
        };
        let update = |kind: &str| Update {
            from: thing(kind, "zone=a"),
            to: thing(kind, "zone=b"),
        };
        let planned = |kind: &str| {
            changes::<Things>(
                &[thing(kind, "zone=b")],
                vec![Found::owned(thing(kind, "zone=a"))],
            )
        };
        assert_eq!(
            planned("machine"),
            Ok(vec![Change::Replace(update("machine"))])
        );
        assert_eq!(
            planned("record"),
            Ok(vec![Change::Update(update("record"))])
        );
    }

    #[tokio::test]
    async fn apply_leaves_a_deletion_of_a_thing_that_changed_since_the_plan() {
        let setting = |state: &str| Resource {
            kind: "setting".into(),
            name: "ssl".into(),
            state: state.into(),
        };
        let account = Memory::default();
        account
            .existing
            .borrow_mut()
            .push(Found::owned(setting("full")));
        let planned = plan::<Things>(&account, &[]).await.expect("a plan");
        account.existing.borrow_mut()[0].thing = setting("strict");
        let outcome = apply::<Things>(&account, &[], &planned[0], "image").await;
        assert_matches!(outcome, Ok(Outcome::Left(_)));
    }

    #[tokio::test]
    async fn apply_completes_a_creation_an_earlier_attempt_left_part_done() {
        let setting = |state: &str| Resource {
            kind: "setting".into(),
            name: "ssl".into(),
            state: state.into(),
        };
        let configured = [setting("strict")];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &configured).await.expect("a plan");
        account
            .existing
            .borrow_mut()
            .push(Found::owned(setting("default")));
        let outcome = apply::<Things>(&account, &configured, &planned[0], "image").await;
        assert_eq!(outcome, Ok(Outcome::Applied));
        let existing = account.existing.borrow().clone();
        assert_eq!(existing, [Found::owned(setting("strict"))]);
    }

    #[tokio::test]
    async fn apply_finds_applied_a_change_the_account_already_holds() {
        let configured = [Resource {
            kind: "setting".into(),
            name: "ssl".into(),
            state: "strict".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &configured).await.expect("a plan");
        account
            .existing
            .borrow_mut()
            .push(Found::owned(configured[0].clone()));
        let outcome = apply::<Things>(&account, &configured, &planned[0], "image").await;
        assert_eq!(outcome, Ok(Outcome::Applied));
        assert_eq!(account.created_from.borrow().len(), 0);
    }

    #[tokio::test]
    async fn a_record_sent_again_beside_another_of_its_name_is_found_applied() {
        let record = |address: &str| resource("record", "example.org A", address);
        let configured = ["192.0.2.1", "192.0.2.2"].map(record);
        let account = Memory::default();
        let mut outcomes = Vec::new();
        for configured in [&configured[..], &[]] {
            let planned = plan::<Records>(&account, configured).await.expect("a plan");
            for change in planned.iter().flat_map(|change| [change, change]) {
                outcomes.push(apply::<Records>(&account, configured, change, "image").await);
            }
        }
        let applied = outcomes
            .iter()
            .filter(|outcome| **outcome == Ok(Outcome::Applied));
        assert_eq!((applied.count(), outcomes.len()), (8, 8));
        assert_eq!(*account.existing.borrow(), []);
    }

    #[tokio::test]
    async fn a_change_the_account_refuses_is_an_error() {
        let configured = [Resource {
            kind: "record".into(),
            name: "a".into(),
            state: "refused".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &configured).await.expect("a plan");
        let outcome = apply::<Things>(&account, &configured, &planned[0], "image").await;
        assert_eq!(outcome, Err(Error::Reject("refused".into())));
    }

    #[tokio::test]
    async fn a_thing_is_created_from_the_content_its_request_carries() {
        let configured = [Resource {
            kind: "machine".into(),
            name: "forge".into(),
            state: "zone=a".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &configured).await.expect("a plan");
        let outcome = apply::<Things>(&account, &configured, &planned[0], "image").await;
        assert_eq!(outcome, Ok(Outcome::Applied));
        assert_eq!(*account.created_from.borrow(), ["image"]);
    }

    #[tokio::test]
    async fn a_creation_by_a_request_without_content_is_rejected() {
        let configured = [Resource {
            kind: "machine".into(),
            name: "forge".into(),
            state: "zone=a".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &configured).await.expect("a plan");
        let outcome = change::<Things>(&account, &configured, &planned[0]).await;
        let rejected = "nothing to create machine `forge` from".to_owned();
        assert_eq!(outcome, Err(Error::Reject(rejected)));
        assert_eq!(*account.created_from.borrow(), Vec::<&str>::new());
    }

    /// Returns any thing of two kinds, three names and three states.
    fn any_thing() -> impl Strategy<Value = Resource> {
        let state = select(["1", "2", "3"].as_slice());
        let thing = (
            select(["record", "machine"].as_slice()),
            select(["a", "b", "c"].as_slice()),
        );
        (thing, state).prop_map(|((kind, name), state)| Resource {
            kind: kind.into(),
            name: name.into(),
            state: state.into(),
        })
    }

    /// Returns any configuration of things of kind `K`, as the files configure them: each thing
    /// once, so no two have one name, or, where things of `K` share names, one name and one state.
    /// The files configure a host once, and a vendor refuses a record identical to another.
    fn any_configured<K: Kind>() -> impl Strategy<Value = Vec<Resource>> {
        vec(any_thing(), 0..6).prop_map(|things| {
            let mut configured: Vec<Resource> = Vec::new();
            for thing in things {
                let same = |other: &Resource| {
                    super::named(other, &thing) && (!K::SHARED_NAMES || other.state == thing.state)
                };
                if !configured.iter().any(same) {
                    configured.push(thing);
                }
            }
            configured
        })
    }

    /// Returns any account: things, each owned by the locket or not.
    fn any_account() -> impl Strategy<Value = Vec<Found<Resource>>> {
        let existing =
            (any_thing(), any::<bool>()).prop_map(|(thing, owned)| Found { thing, owned });
        vec(existing, 0..6)
    }

    /// Returns the things `existing` after `apply` has applied each change of the plan for
    /// `configured` of things of kind `K`, each sent `sent` times, as a change is sent again after
    /// its answer is lost; and the outcome of each sending.
    fn applied<K>(
        configured: &[Resource],
        existing: Vec<Found<Resource>>,
        sent: usize,
    ) -> (Vec<Found<Resource>>, Vec<Outcome>)
    where
        K: Kind<
                Account = Memory,
                Configured = Resource,
                Existing = Resource,
                Content = &'static str,
            >,
    {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        let account = Memory {
            existing: RefCell::new(existing),
            created_from: RefCell::default(),
        };
        let outcomes = runtime.expect("a runtime").block_on(async {
            let planned = plan::<K>(&account, configured).await.expect("a plan");
            let mut outcomes = Vec::new();
            for change in planned
                .iter()
                .flat_map(|change| std::iter::repeat_n(change, sent))
            {
                let outcome = apply::<K>(&account, configured, change, "image").await;
                outcomes.push(outcome.expect("an outcome"));
            }
            outcomes
        });
        (account.existing.into_inner(), outcomes)
    }

    /// Returns whether `existing` contains a thing the locket does not own with the name of a thing
    /// of `configured`.
    fn taken(configured: &[Resource], existing: &[Found<Resource>]) -> bool {
        let mut unowned = existing.iter().filter(|existing| !existing.owned);
        unowned.any(|existing| {
            configured
                .iter()
                .any(|configured| super::named(configured, &existing.thing))
        })
    }

    proptest! {
        #[test]
        fn a_plan_is_refused_exactly_when_a_foreign_thing_has_a_configured_name(
            configured in any_configured::<Things>(),
            existing in any_account(),
        ) {
            let refused = changes::<Things>(&configured, existing.clone());
            prop_assert_eq!(refused.is_err(), taken(&configured, &existing));
        }

        #[test]
        fn a_plan_after_its_changes_are_applied_is_empty(
            configured in any_configured::<Things>(),
            existing in any_account(),
        ) {
            prop_assume!(!taken(&configured, &existing));
            let (existing, outcomes) = applied::<Things>(&configured, existing, 1);
            let left = outcomes.iter().filter(|outcome| **outcome != Outcome::Applied);
            prop_assert_eq!(left.count(), 0);
            prop_assert_eq!(changes::<Things>(&configured, existing), Ok(Vec::new()));
        }

        #[test]
        fn a_change_sent_again_after_its_answer_was_lost_is_found_applied_among_shared_names(
            configured in any_configured::<Records>(),
            existing in any_account(),
        ) {
            prop_assume!(!taken(&configured, &existing));
            let (existing, outcomes) = applied::<Records>(&configured, existing, 2);
            let left = outcomes.iter().filter(|outcome| **outcome != Outcome::Applied);
            prop_assert_eq!(left.count(), 0);
            prop_assert_eq!(changes::<Records>(&configured, existing), Ok(Vec::new()));
        }

        #[test]
        fn applying_a_plan_changes_no_foreign_thing(
            configured in any_configured::<Things>(),
            existing in any_account(),
        ) {
            prop_assume!(!taken(&configured, &existing));
            let foreign = |existing: &[Found<Resource>]| -> Vec<Resource> {
                let unowned = existing.iter().filter(|existing| !existing.owned);
                unowned.map(|existing| existing.thing.clone()).collect()
            };
            let before = foreign(&existing);
            let (existing, _) = applied::<Things>(&configured, existing, 1);
            prop_assert_eq!(foreign(&existing), before);
        }
    }

    #[test]
    fn the_owner_text_names_the_locket_by_its_z32_id() {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let [ours, theirs] = ["home", "work"].map(|name| {
            let name = name.parse().expect("a locket's name");
            root.child(&name).id()
        });
        let text = format!("{} cloud", owner(&ours));
        assert_eq!(
            (is_owner(&text, &ours), is_owner(&text, &theirs)),
            (true, false)
        );
    }

    #[test]
    fn machine_settings_round_trip_as_json() {
        /// A vendor's settings for a machine.
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "kebab-case")]
        struct Settings {
            zone: String,
            machine_type: String,
        }
        let settings = Settings {
            zone: "us-central1-a".into(),
            machine_type: "c4a-standard-1".into(),
        };
        let read = super::settings::<Settings>("machine `forge`", &written(&settings));
        assert_eq!(read.expect("the settings"), settings);
    }

    #[test]
    fn settings_with_an_unknown_field_are_invalid() {
        /// A vendor's settings for a machine.
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Settings {
            #[expect(dead_code, reason = "the field only shapes what parses")]
            zone: String,
        }
        let read = super::settings::<Settings>("machine `forge`", r#"{"zone":"a","cores":4}"#);
        assert_matches!(read, Err(super::Error::Settings { what, .. }) if what == "machine `forge`");
    }
}
