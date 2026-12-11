//! What locket's providers share: a vendor's account held to what is stated, plan then apply.
//!
//! A provider exports a resource's interface for its vendor's accounts. Each thing an account
//! holds is of a [`Kind`]: the kind lists what the account holds, each [`Held`] with whether the
//! locket owned it, and makes, changes and deletes one. [`plan`] reads the account and returns
//! the changes that make it hold what is stated, changing nothing: the [`diff`] of the things
//! stated and those the locket owned, each as a [`Resource`] a plan shows, refused where the
//! account holds, unowned, a thing of a stated name. [`apply`] plans again and makes each change
//! consented to that the plan still holds, in order, one outcome each.
//!
//! A provider names the locket as the owner of what it makes, by a label or a description that
//! holds [`owner`], `locket <id>` with the locket's id in z-base-32: [`is_owner`] tells the
//! locket's, alone or followed by more, from another's.
//! A machine's settings are a TOML inline table in its vendor's grammar: [`table`] reads them as
//! the vendor's type, and [`written`] writes that type as a table again.
//!
//! A provider sends a vendor's API its requests through `locket::http`. [`image`] reads a
//! machine's image, decompressed, from the directory the setting [`image::IMAGES`] names, and
//! [`disk`] writes a host's credential where its machine reads it. [`account`] holds an account
//! to its file: the things the file states, each a state in JSON compared as the file states it.

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::{Change, Outcome, Resource, Update, diff};
use locket::schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub mod account;
pub mod disk;
pub mod image;

/// The text an owner starts with, before the locket's id.
const OWNER: &str = "locket ";

/// A kind of thing a vendor's account holds, which a provider makes, changes and deletes.
///
/// A thing is named by its [`Resource`]'s kind and name, and agrees with a stated one of its
/// name where their resources' states are equal once the held one is read as the stated one
/// states it ([`Kind::as_stated`]).
#[allow(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Kind {
    /// The account, as one request reaches it.
    type Account;

    /// A thing of the kind, as stated and as held.
    type Resource: Clone;

    /// Returns `thing` as a plan shows it: its kind, its name, and its state.
    fn resource(thing: &Self::Resource) -> Resource;

    /// Returns `held` as `stated`, the thing stated of its name, reads it: by default, as held.
    fn as_stated(held: &Self::Resource, _stated: &Self::Resource) -> Self::Resource {
        held.clone()
    }

    /// Returns whether changing `from` to `to` makes the thing again: by default, never.
    fn replaces(_from: &Self::Resource, _to: &Self::Resource) -> bool {
        false
    }

    /// Lists what `account` holds of the kind that `stated` may name or the locket made, each
    /// with whether it carries the locket's owner text.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where `stated` is no thing the account can hold, or the account refuses
    /// the read; [`Error::Retry`] where the account cannot answer now.
    async fn list(
        account: &Self::Account,
        stated: &[Self::Resource],
    ) -> Result<Vec<Held<Self::Resource>>>;

    /// Makes `thing`, and returns it as the account then holds it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the account refuses it, and [`Error::Retry`] where it cannot
    /// answer now.
    async fn create(account: &Self::Account, thing: &Self::Resource) -> Result<Self::Resource>;

    /// Changes `from`, as the account holds it, to `to`, and returns it as the account then holds
    /// it.
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn update(
        account: &Self::Account,
        from: &Self::Resource,
        to: &Self::Resource,
    ) -> Result<Self::Resource>;

    /// Deletes `from` and makes `to`, and returns it as the account then holds it: by default,
    /// [`Kind::delete`] then [`Kind::create`].
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn replace(
        account: &Self::Account,
        from: &Self::Resource,
        to: &Self::Resource,
    ) -> Result<Self::Resource> {
        Self::delete(account, from).await?;
        Self::create(account, to).await
    }

    /// Deletes `thing`.
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn delete(account: &Self::Account, thing: &Self::Resource) -> Result<()>;
}

/// A thing an account holds, and whether the locket owned it.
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

/// The things a plan pairs, as its resources show them, and its changes.
struct Planned<T> {
    stated: Vec<(Resource, T)>,
    held: Vec<(Resource, T)>,
    changes: Vec<Change>,
}

/// Returns whether `a` and `b` name the same thing: their kinds and names are equal.
fn named(a: &Resource, b: &Resource) -> bool {
    a.kind == b.kind && a.name == b.name
}

/// Returns the thing of `things` that `resource` shows.
fn thing<'t, T>(things: &'t [(Resource, T)], resource: &Resource) -> Result<&'t T> {
    let found = things.iter().find(|(shown, _)| shown == resource);
    found.map(|(_, thing)| thing).ok_or_else(|| {
        Error::Reject(format!(
            "{} `{}` is not as planned",
            resource.kind, resource.name
        ))
    })
}

/// Returns the plan of `stated` in `account`, with the things it pairs.
async fn planned<K: Kind>(
    account: &K::Account,
    stated: &[K::Resource],
) -> Result<Planned<K::Resource>> {
    let listed = K::list(account, stated).await?;
    paired::<K>(stated, listed)
}

/// Returns the plan of `stated` in an account that holds `listed`, with the things it pairs.
fn paired<K: Kind>(
    stated: &[K::Resource],
    listed: Vec<Held<K::Resource>>,
) -> Result<Planned<K::Resource>> {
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
        return Err(Error::Reject(format!(
            "{} `{}` is held and was not made by this locket",
            resource.kind, resource.name
        )));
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
                let (from, to) = (thing(&held, &update.from)?, thing(&stated, &update.to)?);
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

/// Returns the changes that make `account` hold `stated` of the kind `K`: the [`changes`] of what
/// [`Kind::list`] reads.
///
/// # Errors
///
/// As [`changes`], and the errors of [`Kind::list`].
pub async fn plan<K: Kind>(account: &K::Account, stated: &[K::Resource]) -> Result<Vec<Change>> {
    Ok(planned::<K>(account, stated).await?.changes)
}

/// Returns the changes that make an account that holds `listed` of the kind `K` hold `stated`:
/// the [`diff`] of the things stated and those the locket owned, each held one read as the
/// stated one of its name reads it, an update its kind makes again a replacement.
///
/// # Errors
///
/// [`Error::Reject`] where `listed` holds, unowned, a thing of a stated thing's name.
pub fn changes<K: Kind>(
    stated: &[K::Resource],
    listed: Vec<Held<K::Resource>>,
) -> Result<Vec<Change>> {
    Ok(paired::<K>(stated, listed)?.changes)
}

/// Plans `stated` in `account` again and makes each change of `consented` the plan holds, in
/// order; returns the outcome of each.
///
/// A change the plan no longer holds is [`Outcome::Left`], and made nothing. A change the account
/// refuses is [`Outcome::Failed`] with the account's reason, and the changes after it are still
/// made; where the plan itself is refused, each change fails with its reason.
///
/// # Errors
///
/// [`Error::Retry`] where the account cannot answer now: the changes before it are made, and a
/// new plan holds the rest.
pub async fn apply<K: Kind>(
    account: &K::Account,
    stated: &[K::Resource],
    consented: &[Change],
) -> Result<Vec<Outcome>> {
    let planned = match planned::<K>(account, stated).await {
        Ok(planned) => planned,
        Err(Error::Reject(reason)) => {
            return Ok(consented
                .iter()
                .map(|_| Outcome::Failed(reason.clone()))
                .collect());
        }
        Err(retry @ Error::Retry(_)) => return Err(retry),
    };
    let mut planning = planned.changes.clone();
    let mut outcomes = Vec::with_capacity(consented.len());
    for change in consented {
        let Some(at) = planning.iter().position(|planned| planned == change) else {
            outcomes.push(Outcome::Left(format!(
                "a plan made now no longer holds {} `{}` as consented",
                change.resource().kind,
                change.resource().name
            )));
            continue;
        };
        planning.remove(at);
        let made = make::<K>(account, &planned, change).await;
        outcomes.push(match made {
            Ok(outcome) => outcome,
            Err(Error::Reject(reason)) => Outcome::Failed(reason),
            Err(retry @ Error::Retry(_)) => return Err(retry),
        });
    }
    Ok(outcomes)
}

/// Makes `change`, a change of `planned`, in `account`, and returns its outcome.
async fn make<K: Kind>(
    account: &K::Account,
    planned: &Planned<K::Resource>,
    change: &Change,
) -> Result<Outcome> {
    let made = |made: K::Resource, stated: &K::Resource| {
        Outcome::Made(K::resource(&K::as_stated(&made, stated)))
    };
    match change {
        Change::Create(resource) => {
            let to = thing(&planned.stated, resource)?;
            Ok(made(K::create(account, to).await?, to))
        }
        Change::Update(Update { from, to }) => {
            let (from, to) = (thing(&planned.held, from)?, thing(&planned.stated, to)?);
            Ok(made(K::update(account, from, to).await?, to))
        }
        Change::Replace(Update { from, to }) => {
            let (from, to) = (thing(&planned.held, from)?, thing(&planned.stated, to)?);
            Ok(made(K::replace(account, from, to).await?, to))
        }
        Change::Delete(resource) => {
            K::delete(account, thing(&planned.held, resource)?).await?;
            Ok(Outcome::Deleted)
        }
    }
}

/// Returns `table`, the TOML inline table of the settings of `what`, read as its vendor's grammar
/// `T`.
///
/// # Errors
///
/// [`Error::Reject`] naming `what` and what the grammar refuses: text that is no TOML inline
/// table, a field `T` does not know, or a value it does not parse.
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
/// let settings: Settings = locket_provider::table("machine `forge`", r#"{ zone = "us-central1-a" }"#)?;
/// assert_eq!(settings.zone, "us-central1-a");
/// let refused = locket_provider::table::<Settings>("machine `forge`", r#"{ zone = "a", cores = 4 }"#);
/// assert!(refused.is_err());
/// # Ok::<(), locket::schema::Error>(())
/// ```
pub fn table<T: DeserializeOwned>(what: &str, table: &str) -> Result<T> {
    let refused = |error: toml::de::Error| {
        Error::Reject(format!("invalid settings of {what}: {}", error.message()))
    };
    let value = toml::de::ValueDeserializer::parse(table).map_err(refused)?;
    T::deserialize(value).map_err(refused)
}

/// Returns `settings` as a machine's `settings` holds them: a TOML inline table of its fields, in
/// their order.
///
/// # Panics
///
/// Panics where `T` is no struct of TOML's values, which a vendor's settings are.
pub fn written<T: Serialize>(settings: &T) -> String {
    let mut table = String::new();
    settings
        .serialize(toml::ser::ValueSerializer::new(&mut table))
        .expect("a vendor's settings are a struct of TOML's values");
    table
}

/// Returns the text that names the locket `locket` as the owner of what a provider makes:
/// `locket <id>`, the locket's id in z-base-32 ([`Id::to_z32`]).
///
/// # Examples
///
/// ```
/// use locket::schema::identity::{Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?).id();
/// let owner = locket_provider::owner(&locket);
/// assert_eq!(owner, format!("locket {}", locket.to_z32()));
/// assert!(locket_provider::is_owner(&owner, &locket));
/// # Ok::<(), locket::schema::identity::Error>(())
/// ```
pub fn owner(locket: &Id<Locket>) -> String {
    format!("{OWNER}{}", locket.to_z32())
}

/// Returns whether `text` names the locket `locket` as owner: `locket <id>`, alone or followed
/// by a space and what else it says, whose id in z-base-32 is the locket's.
pub fn is_owner(text: &str, locket: &Id<Locket>) -> bool {
    let Some(owned) = text.strip_prefix(OWNER) else {
        return false;
    };
    let id = owned.split_once(' ').map_or(owned, |(id, _)| id);
    Id::<Locket>::from_z32(id).is_ok_and(|id| id == *locket)
}
