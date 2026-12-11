//! What locket's providers share: a vendor's account held to what is stated, plan then apply.
//!
//! A provider exports a resource's interface for its vendor's accounts. Each thing an account
//! holds is of a [`Kind`]: the kind lists what the account holds, each [`Held`] with whether the
//! locket owned it, and makes, changes and deletes one. [`plan`] reads the account and returns
//! the changes that make it hold what is stated, changing nothing: the [`diff`] of the things
//! stated and those the locket owned, each as a [`Resource`] a plan shows, refused where the
//! account holds, unowned, a thing of a stated name. [`apply`] plans again and makes the one
//! change consented to where the plan still holds it, with the [`Kind::Content`] its request
//! carries, which a change that makes a thing makes it from.
//!
//! A provider names the locket as the owner of what it makes, by a label or a description that
//! holds [`owner`], `locket <id>` with the locket's id in z-base-32: [`is_owner`] tells the
//! locket's, alone or followed by more, from another's.
//! A machine's settings are a TOML inline table in its vendor's grammar: [`table`] reads them as
//! the vendor's type, and [`written`] writes that type as a table again.
//!
//! A provider sends a vendor's API its requests through [`http`]: a bearer token and JSON, and
//! the vendor's answer of an error read as a failure that may pass or not. [`image`] reads a
//! machine's image, decompressed, from the stream of the request that makes it, and [`disk`]
//! writes a host's credential on the volume its machine mounts. [`account`] holds an account to
//! its file: the things the file states, each a state in JSON compared as the file states it.

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::{Change, Outcome, Resource, Update, diff};
use locket::schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub mod account;
pub mod disk;
pub mod http;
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

    /// What a thing is made from beside its state, which the request that makes it carries and
    /// [`Kind::create`] and [`Kind::replace`] take: a machine's image; `()` for a kind made from
    /// its state alone.
    type Content;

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

    /// Makes `thing` from `content`, and returns it as the account then holds it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the account refuses it, and [`Error::Retry`] where it cannot
    /// answer now.
    async fn create(
        account: &Self::Account,
        thing: &Self::Resource,
        content: Self::Content,
    ) -> Result<Self::Resource>;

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

    /// Deletes `from` and makes `to` from `content`, and returns it as the account then holds it:
    /// by default, [`Kind::delete`] then [`Kind::create`].
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn replace(
        account: &Self::Account,
        from: &Self::Resource,
        to: &Self::Resource,
        content: Self::Content,
    ) -> Result<Self::Resource> {
        Self::delete(account, from).await?;
        Self::create(account, to, content).await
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

/// Plans `stated` in `account` again and makes `consented` where the plan holds it, a creation or
/// a replacement from `content`; returns its outcome.
///
/// A change the plan no longer holds is [`Outcome::Left`], and made nothing. A change the account
/// refuses, or whose plan is refused, is [`Outcome::Failed`] with the reason. `content` is
/// dropped unread where the change makes nothing.
///
/// # Errors
///
/// [`Error::Retry`] where the account cannot answer now: a new plan holds the change.
pub async fn apply<K: Kind>(
    account: &K::Account,
    stated: &[K::Resource],
    consented: &Change,
    content: K::Content,
) -> Result<Outcome> {
    let planned = match planned::<K>(account, stated).await {
        Ok(planned) => planned,
        Err(Error::Reject(reason)) => return Ok(Outcome::Failed(reason)),
        Err(retry @ Error::Retry(_)) => return Err(retry),
    };
    if !planned.changes.contains(consented) {
        let resource = consented.resource();
        return Ok(Outcome::Left(format!(
            "a plan made now no longer holds {} `{}` as consented",
            resource.kind, resource.name
        )));
    }
    match make::<K>(account, &planned, consented, content).await {
        Ok(outcome) => Ok(outcome),
        Err(Error::Reject(reason)) => Ok(Outcome::Failed(reason)),
        Err(retry @ Error::Retry(_)) => Err(retry),
    }
}

/// Makes `change`, a change of `planned`, in `account`, a creation or a replacement from
/// `content`, and returns its outcome.
async fn make<K: Kind>(
    account: &K::Account,
    planned: &Planned<K::Resource>,
    change: &Change,
    content: K::Content,
) -> Result<Outcome> {
    let made = |made: K::Resource, stated: &K::Resource| {
        Outcome::Made(K::resource(&K::as_stated(&made, stated)))
    };
    match change {
        Change::Create(resource) => {
            let to = thing(&planned.stated, resource)?;
            Ok(made(K::create(account, to, content).await?, to))
        }
        Change::Update(Update { from, to }) => {
            let (from, to) = (thing(&planned.held, from)?, thing(&planned.stated, to)?);
            Ok(made(K::update(account, from, to).await?, to))
        }
        Change::Replace(Update { from, to }) => {
            let (from, to) = (thing(&planned.held, from)?, thing(&planned.stated, to)?);
            Ok(made(K::replace(account, from, to, content).await?, to))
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

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::cell::RefCell;

    use locket::schema::identity::{Root, Seed};
    use locket::schema::provider::{Change, Outcome, Resource, Update};
    use locket::schema::{Error, Result};
    use serde::{Deserialize, Serialize};

    use super::{Held, Kind, apply, changes, is_owner, owner, plan, table, written};

    /// An account in memory: each thing it holds, with whether the locket owns it, and the
    /// content each thing it made was made from.
    #[derive(Default)]
    struct Memory {
        held: RefCell<Vec<Held<Resource>>>,
        made_from: RefCell<Vec<&'static str>>,
    }

    /// Things held as their resources, each made from a text: a `machine` is made again by any
    /// change, and the account refuses to make a thing whose state is `refused`.
    struct Things;

    impl Kind for Things {
        type Account = Memory;
        type Resource = Resource;
        type Content = &'static str;

        fn resource(thing: &Resource) -> Resource {
            thing.clone()
        }

        fn replaces(from: &Resource, _: &Resource) -> bool {
            from.kind == "machine"
        }

        async fn list(account: &Memory, _: &[Resource]) -> Result<Vec<Held<Resource>>> {
            Ok(account.held.borrow().clone())
        }

        async fn create(
            account: &Memory,
            thing: &Resource,
            content: &'static str,
        ) -> Result<Resource> {
            if thing.state == "refused" {
                return Err(Error::Reject("refused".into()));
            }
            account.held.borrow_mut().push(Held::owned(thing.clone()));
            account.made_from.borrow_mut().push(content);
            Ok(thing.clone())
        }

        async fn update(_: &Memory, _: &Resource, to: &Resource) -> Result<Resource> {
            Ok(to.clone())
        }

        async fn delete(_: &Memory, _: &Resource) -> Result<()> {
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
        assert_matches!(planned, Err(Error::Reject(_)));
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
    async fn a_change_the_account_refuses_fails_with_its_reason() {
        let stated = [Resource {
            kind: "record".into(),
            name: "a".into(),
            state: "refused".into(),
        }];
        let account = Memory::default();
        let planned = plan::<Things>(&account, &stated).await.expect("a plan");
        let outcome = apply::<Things>(&account, &stated, &planned[0], "image").await;
        assert_eq!(outcome, Ok(Outcome::Failed("refused".into())));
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
        assert_eq!(outcome, Ok(Outcome::Made(stated[0].clone())));
        assert_eq!(*account.made_from.borrow(), ["image"]);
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
    fn machine_settings_round_trip_as_a_toml_inline_table() {
        /// A vendor's settings of a machine.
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
        let read = table::<Settings>("machine `forge`", &written(&settings));
        assert_eq!(read, Ok(settings));
        let unknown = r#"{ zone = "a", machine-type = "b", cores = 4 }"#;
        let read = table::<Settings>("machine `forge`", unknown);
        assert_matches!(read, Err(Error::Reject(_)));
    }
}
