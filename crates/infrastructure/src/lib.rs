//! Code shared by locket's providers, which keep a vendor's account in the configured state by
//! planning changes and then applying them.
//!
//! A provider exports a resource interface for a vendor's accounts. Each thing in an account has
//! a [`Kind`]. The kind lists the things in the account, each as a [`Held`] with whether the
//! locket owns it, and creates, updates and deletes them. [`plan`] reads the account and returns
//! the changes needed to reach the configured state, without changing anything. The changes are
//! the `diff` of the configured things and the things the locket owns, each as a [`Resource`]
//! that a plan displays. Planning is refused ([`Refused::Unowned`]) if the account contains a
//! thing with a configured name that the locket does not own. [`apply`] plans again and applies
//! the one consented change if the new plan still contains it. A change that creates a thing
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
//! bodies; each failure is an [`http::Error`], transient or not.
//! [`image`] reads a machine's image, decompressed, from the stream of the request that creates
//! the machine, and [`disk`] writes the host's credential, which the same request carries, to the
//! ESP of that disk as the bytes pass through. [`account`] keeps an account in the state its settings configure: each thing they
//! configure has a JSON state, compared in the form the settings use.

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::{Change, Outcome, Resource, Update};
use locket::schema::{Error, Result, Transient};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub mod account;
pub mod disk;
pub mod http;
pub mod image;

/// The text an owner starts with, before the locket's id.
const OWNER: &str = "locket ";

/// A kind of thing in a vendor's account, which a provider creates, updates and deletes.
///
/// A thing is identified by the kind and name of its [`Resource`]. An existing thing matches the
/// configured thing of the same name if their resource states are equal after the existing one
/// is converted to the configured form ([`Kind::as_stated`]).
#[expect(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Kind {
    /// The account, as a single request accesses it.
    type Account;

    /// A thing of this kind, either configured or existing.
    type Resource: Clone;

    /// The input a thing is created from besides its state, such as a machine's image and its
    /// host's credential. The request that creates the thing carries it, and [`Kind::create`] and
    /// [`Kind::replace`] take it. It is `()` for a kind created from its state alone.
    type Content;

    /// What [`Kind::list`] read of the account besides its things, such as the vendor's ids of
    /// them. Each change of the plan receives it. It is `()` for a kind whose changes need
    /// nothing more.
    type Listed;

    /// Returns `thing` as a plan displays it, with its kind, name and state.
    fn resource(thing: &Self::Resource) -> Resource;

    /// Returns `held` in the form used by `stated`, the configured thing of the same name. The
    /// default returns `held` unchanged.
    fn as_stated(held: &Self::Resource, _stated: &Self::Resource) -> Self::Resource {
        held.clone()
    }

    /// Returns whether changing `from` to `to` recreates the thing. The default returns `false`.
    fn replaces(_from: &Self::Resource, _to: &Self::Resource) -> bool {
        false
    }

    /// Lists the things of this kind in `account` that `stated` may name or that the locket
    /// created, each with whether it carries the locket's owner text, and what the changes need
    /// of the listing.
    ///
    /// # Errors
    ///
    /// [`Reject`] if `stated` is not a thing the account can contain, or the account rejects the
    /// read; [`Retry`] if the account cannot respond now.
    ///
    /// [`Reject`]: locket::schema::Error::Reject
    /// [`Retry`]: locket::schema::Error::Retry
    async fn list(
        account: &Self::Account,
        stated: &[Self::Resource],
    ) -> Result<(Vec<Held<Self::Resource>>, Self::Listed)>;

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
        thing: &Self::Resource,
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
        from: &Self::Resource,
        to: &Self::Resource,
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
        from: &Self::Resource,
        to: &Self::Resource,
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
        thing: &Self::Resource,
    ) -> Result<()>;
}

/// A plan that the things in an account refuse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The account contains a thing with the name of a configured thing, and the locket does not
    /// own it.
    #[error("{kind} `{name}` exists and is not owned by this locket")]
    Unowned {
        /// The thing's kind.
        kind: String,
        /// The thing's name.
        name: String,
    },
}

impl Transient for Refused {
    /// Returns `false`: the same plan of the same things is refused again.
    fn is_transient(&self) -> bool {
        false
    }
}

/// A thing that exists in an account, and whether the locket owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held<T> {
    /// The thing.
    pub thing: T,
    /// Whether it carries the locket's owner text.
    pub owned: bool,
}

impl<T> Held<T> {
    /// Returns `thing`, owned by the locket.
    pub fn owned(thing: T) -> Held<T> {
        Held { thing, owned: true }
    }
}

/// The configured and existing things a plan compares, each with its resource, and the plan's
/// changes.
struct Planned<T> {
    stated: Vec<(Resource, T)>,
    held: Vec<(Resource, T)>,
    changes: Vec<Change>,
}

/// Returns the changes that turn an account whose resources owned by the locket are `held` into
/// one whose resources are `stated`.
///
/// A resource is identified by its kind and name. An existing resource with the name of a
/// declared one is updated to it, unless their states are equal, and an existing resource whose
/// name is not declared is deleted. Each declared resource is first paired with an existing
/// resource of the same name and state, so among several resources with the same name, only
/// those that differ change. The changes follow the order of `stated`, then of `held`.
fn diff(stated: Vec<Resource>, held: Vec<Resource>) -> Vec<Change> {
    let mut held: Vec<Option<Resource>> = held.into_iter().map(Some).collect();
    let mut unpaired = Vec::new();
    for stated in stated {
        let agreeing = held
            .iter_mut()
            .find(|held| held.as_ref().is_some_and(|held| *held == stated));
        match agreeing {
            Some(held) => *held = None,
            None => unpaired.push(stated),
        }
    }
    let mut changes = Vec::new();
    for to in unpaired {
        let from = held
            .iter_mut()
            .find(|held| held.as_ref().is_some_and(|held| named(held, &to)))
            .and_then(Option::take);
        changes.push(match from {
            Some(from) => Change::Update(Update { from, to }),
            None => Change::Create(to),
        });
    }
    changes.extend(held.into_iter().flatten().map(Change::Delete));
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

/// Returns the plan for `stated` in `account`, with the things it compares, and what the changes
/// need of the listing.
async fn planned<K: Kind>(
    account: &K::Account,
    stated: &[K::Resource],
) -> Result<(Planned<K::Resource>, K::Listed)> {
    let (held, listed) = K::list(account, stated).await?;
    Ok((paired::<K>(stated, held)?, listed))
}

/// Returns the plan for `stated` in an account that contains `listed`, with the things it
/// compares.
///
/// # Errors
///
/// Returns [`Refused::Unowned`] for a configured name that `listed` holds unowned.
fn paired<K: Kind>(
    stated: &[K::Resource],
    listed: Vec<Held<K::Resource>>,
) -> Result<Planned<K::Resource>, Refused> {
    let stated: Vec<(Resource, K::Resource)> = stated
        .iter()
        .map(|thing| (K::resource(thing), thing.clone()))
        .collect();
    let unowned = listed.iter().filter(|held| !held.owned);
    let unowned: Vec<Resource> = unowned.map(|held| K::resource(&held.thing)).collect();
    let taken = stated.iter().find_map(|(resource, _)| {
        unowned
            .iter()
            .any(|held| named(held, resource))
            .then_some(resource)
    });
    if let Some(resource) = taken {
        return Err(Refused::Unowned {
            kind: resource.kind.clone(),
            name: resource.name.clone(),
        });
    }
    let held: Vec<(Resource, K::Resource)> = listed
        .into_iter()
        .filter(|held| held.owned)
        .map(|held| {
            let shown = K::resource(&held.thing);
            let of = stated.iter().find(|(resource, _)| named(resource, &shown));
            let thing = match of {
                Some((_, stated)) => K::as_stated(&held.thing, stated),
                None => held.thing,
            };
            (K::resource(&thing), thing)
        })
        .collect();
    let changes = diff(
        stated
            .iter()
            .map(|(resource, _)| resource.clone())
            .collect(),
        held.iter().map(|(resource, _)| resource.clone()).collect(),
    );
    let mut replaced = Vec::with_capacity(changes.len());
    for change in changes {
        replaced.push(match change {
            Change::Update(update) => {
                let (from, to) = (thing(&held, &update.from), thing(&stated, &update.to));
                if K::replaces(from, to) {
                    Change::Replace(update)
                } else {
                    Change::Update(update)
                }
            }
            change => change,
        });
    }
    Ok(Planned {
        stated,
        held,
        changes: replaced,
    })
}

/// Returns the changes that bring the things of kind `K` in `account` to `stated`, computed from
/// the result of [`Kind::list`].
///
/// The changes are the `diff` of the configured things and the things the locket owns. Each
/// existing thing is first converted to the form of the configured thing of the same name, and
/// an update that the kind performs by recreating the thing becomes a replacement.
///
/// # Errors
///
/// [`Refused::Unowned`] if the account contains a thing that the locket does not own with the
/// name of a configured thing, and the errors of [`Kind::list`].
pub async fn plan<K: Kind>(account: &K::Account, stated: &[K::Resource]) -> Result<Vec<Change>> {
    let (planned, _) = planned::<K>(account, stated).await?;
    Ok(planned.changes)
}

/// Plans `stated` in `account` again and applies `consented` if the new plan contains it, and
/// returns the outcome. A creation or a replacement creates the thing from `content`.
///
/// If the new plan no longer contains the change, the outcome is [`Outcome::Left`] and nothing
/// is changed. `content` is dropped unread if the change creates nothing.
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
    stated: &[K::Resource],
    consented: &Change,
    content: K::Content,
) -> Result<Outcome> {
    applied::<K>(account, stated, consented, Some(content)).await
}

/// Plans `stated` in `account` again and applies `consented` if the new plan contains it, and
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
    stated: &[K::Resource],
    consented: &Change,
) -> Result<Outcome> {
    applied::<K>(account, stated, consented, None).await
}

/// Plans `stated` in `account` again and applies `consented` if the new plan contains it, and
/// returns the outcome. A creation or a replacement creates the thing from `content`, and is
/// rejected without it.
async fn applied<K: Kind>(
    account: &K::Account,
    stated: &[K::Resource],
    consented: &Change,
    content: Option<K::Content>,
) -> Result<Outcome> {
    let (planned, listed) = planned::<K>(account, stated).await?;
    if !planned.changes.contains(consented) {
        let changed = "the account changed since the plan was approved";
        return Ok(Outcome::Left(changed.to_owned()));
    }
    let content = || {
        let resource = consented.resource();
        let (kind, name) = (&resource.kind, &resource.name);
        content.ok_or_else(|| Error::Reject(format!("nothing to create {kind} `{name}` from")))
    };
    let (held, stated) = (&planned.held, &planned.stated);
    match consented {
        Change::Create(resource) => {
            K::create(account, &listed, thing(stated, resource), content()?).await?;
        }
        Change::Update(Update { from, to }) => {
            let (from, to) = (thing(held, from), thing(stated, to));
            K::update(account, &listed, from, to).await?;
        }
        Change::Replace(Update { from, to }) => {
            let (from, to) = (thing(held, from), thing(stated, to));
            K::replace(account, &listed, from, to, content()?).await?;
        }
        Change::Delete(resource) => K::delete(account, &listed, thing(held, resource)).await?,
    }
    Ok(Outcome::Applied)
}

/// Settings that do not parse as the vendor's type.
#[derive(Debug, thiserror::Error)]
#[error("invalid settings for {what}")]
pub struct InvalidSettings {
    /// What the settings are of, such as ``machine `forge` ``.
    pub what: String,
    /// Why they do not parse.
    #[source]
    pub source: serde_json::Error,
}

impl Transient for InvalidSettings {
    /// Returns `false`: the same settings are refused again.
    fn is_transient(&self) -> bool {
        false
    }
}

/// Parses `settings`, the JSON of the settings of `what`, as the vendor's type `T`.
///
/// # Errors
///
/// Returns [`InvalidSettings`] if the text is not JSON, has a field unknown to `T`, or has a value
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
pub fn settings<T: DeserializeOwned>(what: &str, settings: &str) -> Result<T, InvalidSettings> {
    serde_json::from_str(settings).map_err(|source| InvalidSettings {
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

    use super::{
        Held, InvalidSettings, Kind, Refused, apply, change, diff, is_owner, owner, paired, plan,
        written,
    };

    /// Returns the changes that bring an account containing `listed` to `stated`.
    fn changes<K: Kind>(
        stated: &[K::Resource],
        listed: Vec<Held<K::Resource>>,
    ) -> Result<Vec<Change>, Refused> {
        Ok(paired::<K>(stated, listed)?.changes)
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
        let stated = vec![
            resource("setting", "ipv6", "on"),
            resource("setting", "ssl", "strict"),
        ];
        let held = vec![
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
        assert_eq!(diff(stated, held), changes);
    }

    #[test]
    fn diff_changes_only_the_differing_of_one_name() {
        let record = |address: &str| resource("record", "example.org A", address);
        let stated = ["192.0.2.1", "192.0.2.2", "192.0.2.3"].map(record).to_vec();
        let held = ["192.0.2.9", "192.0.2.2", "192.0.2.1"].map(record).to_vec();
        let update = Update {
            from: record("192.0.2.9"),
            to: record("192.0.2.3"),
        };
        assert_eq!(diff(stated, held), [Change::Update(update)]);
    }

    /// An in-memory account: the things it contains, with whether the locket owns each, and the
    /// content each created thing was created from.
    #[derive(Default)]
    struct Memory {
        held: RefCell<Vec<Held<Resource>>>,
        made_from: RefCell<Vec<&'static str>>,
    }

    /// Things stored as their resources, each created from a text. Any change to a `machine`
    /// recreates it, and the account rejects creating a thing whose state is `refused`. An update
    /// changes the first owned thing equal to `from`, and a deletion removes it.
    struct Things;

    impl Kind for Things {
        type Account = Memory;
        type Resource = Resource;
        type Content = &'static str;
        type Listed = ();

        fn resource(thing: &Resource) -> Resource {
            thing.clone()
        }

        fn replaces(from: &Resource, _: &Resource) -> bool {
            from.kind == "machine"
        }

        async fn list(account: &Memory, _: &[Resource]) -> Result<(Vec<Held<Resource>>, ())> {
            Ok((account.held.borrow().clone(), ()))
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
            account.held.borrow_mut().push(Held::owned(thing.clone()));
            account.made_from.borrow_mut().push(content);
            Ok(())
        }

        async fn update(account: &Memory, (): &(), from: &Resource, to: &Resource) -> Result<()> {
            let mut held = account.held.borrow_mut();
            let found = held
                .iter_mut()
                .find(|held| held.owned && held.thing == *from);
            found.expect("a planned thing").thing = to.clone();
            Ok(())
        }

        async fn delete(account: &Memory, (): &(), thing: &Resource) -> Result<()> {
            let mut held = account.held.borrow_mut();
            let found = held
                .iter()
                .position(|held| held.owned && held.thing == *thing);
            held.remove(found.expect("a planned thing"));
            Ok(())
        }
    }

    #[test]
    fn a_plan_refuses_a_stated_name_held_unowned() {
        let setting = |state: &str| Resource {
            kind: "setting".into(),
            name: "ssl".into(),
            state: state.into(),
        };
        let held = vec![Held {
            thing: setting("full"),
            owned: false,
        }];
        let planned = changes::<Things>(&[setting("strict")], held);
        let unowned = Refused::Unowned {
            kind: "setting".into(),
            name: "ssl".into(),
        };
        assert_eq!(planned, Err(unowned));
    }

    #[test]
    fn a_plan_never_deletes_what_the_locket_does_not_own() {
        let setting = |name: &str| Resource {
            kind: "setting".into(),
            name: name.into(),
            state: "on".into(),
        };
        let unowned = Held {
            thing: setting("ipv6"),
            owned: false,
        };
        let held = vec![unowned, Held::owned(setting("brotli"))];
        let planned = changes::<Things>(&[], held);
        assert_eq!(planned, Ok(vec![Change::Delete(setting("brotli"))]));
    }

    #[test]
    fn an_update_that_remakes_the_thing_is_a_replace() {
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
                vec![Held::owned(thing(kind, "zone=a"))],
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
    async fn apply_leaves_a_change_the_new_plan_does_not_hold() {
        let stated = [Resource {
            kind: "setting".into(),
            name: "ssl".into(),
            state: "strict".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &stated).await.expect("a plan");
        account
            .held
            .borrow_mut()
            .push(Held::owned(stated[0].clone()));
        let outcome = apply::<Things>(&account, &stated, &planned[0], "image").await;
        assert_matches!(outcome, Ok(Outcome::Left(_)));
    }

    #[tokio::test]
    async fn a_change_the_account_refuses_is_an_error() {
        let stated = [Resource {
            kind: "record".into(),
            name: "a".into(),
            state: "refused".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &stated).await.expect("a plan");
        let outcome = apply::<Things>(&account, &stated, &planned[0], "image").await;
        assert_eq!(outcome, Err(Error::Reject("refused".into())));
    }

    #[tokio::test]
    async fn a_creation_is_made_from_the_content_its_request_carries() {
        let stated = [Resource {
            kind: "machine".into(),
            name: "forge".into(),
            state: "zone=a".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &stated).await.expect("a plan");
        let outcome = apply::<Things>(&account, &stated, &planned[0], "image").await;
        assert_eq!(outcome, Ok(Outcome::Applied));
        assert_eq!(*account.made_from.borrow(), ["image"]);
    }

    #[tokio::test]
    async fn a_creation_by_a_request_without_content_is_rejected() {
        let stated = [Resource {
            kind: "machine".into(),
            name: "forge".into(),
            state: "zone=a".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &stated).await.expect("a plan");
        let outcome = change::<Things>(&account, &stated, &planned[0]).await;
        let rejected = "nothing to create machine `forge` from".to_owned();
        assert_eq!(outcome, Err(Error::Reject(rejected)));
        assert_eq!(*account.made_from.borrow(), Vec::<&str>::new());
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

    /// Returns any account: things, each owned by the locket or not.
    fn any_account() -> impl Strategy<Value = Vec<Held<Resource>>> {
        let held = (any_thing(), any::<bool>()).prop_map(|(thing, owned)| Held { thing, owned });
        vec(held, 0..6)
    }

    /// Returns the things `held` after `apply` has applied each change of the plan for `stated`,
    /// and the outcome of each change.
    fn applied(
        stated: &[Resource],
        held: Vec<Held<Resource>>,
    ) -> (Vec<Held<Resource>>, Vec<Outcome>) {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        let account = Memory {
            held: RefCell::new(held),
            made_from: RefCell::default(),
        };
        let outcomes = runtime.expect("a runtime").block_on(async {
            let planned = plan::<Things>(&account, stated).await.expect("a plan");
            let mut outcomes = Vec::new();
            for change in &planned {
                let outcome = apply::<Things>(&account, stated, change, "image").await;
                outcomes.push(outcome.expect("an outcome"));
            }
            outcomes
        });
        (account.held.into_inner(), outcomes)
    }

    /// Returns whether `held` contains a thing the locket does not own with the name of a thing
    /// of `stated`.
    fn taken(stated: &[Resource], held: &[Held<Resource>]) -> bool {
        let mut unowned = held.iter().filter(|held| !held.owned);
        unowned.any(|held| {
            stated
                .iter()
                .any(|stated| super::named(stated, &held.thing))
        })
    }

    proptest! {
        #[test]
        fn a_plan_is_refused_exactly_when_a_foreign_thing_has_a_configured_name(
            stated in vec(any_thing(), 0..6),
            held in any_account(),
        ) {
            let refused = changes::<Things>(&stated, held.clone());
            prop_assert_eq!(matches!(refused, Err(Refused::Unowned { .. })), taken(&stated, &held));
        }

        #[test]
        fn a_plan_after_its_changes_are_applied_is_empty(
            stated in vec(any_thing(), 0..6),
            held in any_account(),
        ) {
            prop_assume!(!taken(&stated, &held));
            let (held, outcomes) = applied(&stated, held);
            let left = outcomes.iter().filter(|outcome| **outcome != Outcome::Applied);
            prop_assert_eq!(left.count(), 0);
            prop_assert_eq!(changes::<Things>(&stated, held), Ok(Vec::new()));
        }

        #[test]
        fn applying_a_plan_changes_no_foreign_thing(
            stated in vec(any_thing(), 0..6),
            held in any_account(),
        ) {
            prop_assume!(!taken(&stated, &held));
            let foreign = |held: &[Held<Resource>]| -> Vec<Resource> {
                let unowned = held.iter().filter(|held| !held.owned);
                unowned.map(|held| held.thing.clone()).collect()
            };
            let before = foreign(&held);
            let (held, _) = applied(&stated, held);
            prop_assert_eq!(foreign(&held), before);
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
        assert_matches!(read, Err(InvalidSettings { what, .. }) if what == "machine `forge`");
    }
}
