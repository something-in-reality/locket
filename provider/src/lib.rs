//! What locket's providers share: a vendor's account held to what is stated, plan then apply.
//!
//! A provider exports a resource's interface for its vendor's accounts. Each thing an account
//! holds is of a [`Kind`]: the kind lists what the account holds, each [`Held`] with whether the
//! locket marked it, and makes, changes and deletes one. [`plan`] reads the account and returns
//! the changes that make it hold what is stated, changing nothing: the [`diff`] of the things
//! stated and those the locket marked, each as a [`Resource`] a plan shows, refused where the
//! account holds, unmarked, a thing of a stated name. [`apply`] plans again and makes each change
//! consented to that the plan still holds, in order, one outcome each.
//!
//! A provider marks what it makes with the locket's [`mark`], `locket <id>` with the locket's id
//! in z-base-32: [`is_mark`] tells the locket's mark, alone or followed by more, from another's.
//! A machine's settings are a TOML inline table in its vendor's grammar: [`table`] reads them as
//! the vendor's type, and [`written`] writes that type as a table again.
//!
//! A provider sends a vendor's API its requests through `locket::http`. [`image`] reads a
//! machine's image, decompressed, from the directory the setting [`image::IMAGES`] names, and
//! [`disk`] writes a host's credential where its machine reads it. [`account`] holds an account
//! to its file: the things the file states, each a state in JSON compared as the file states it.

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::{Change, Outcome, Resource, Update};
use locket::schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub mod account;
pub mod disk;
pub mod image;

/// The text a mark starts with, before the locket's id.
const MARK: &str = "locket ";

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
    type Thing: Clone;

    /// Returns `thing` as a plan shows it: its kind, its name, and its state.
    fn resource(thing: &Self::Thing) -> Resource;

    /// Returns `held` as `stated`, the thing stated of its name, reads it: by default, as held.
    fn as_stated(held: &Self::Thing, _stated: &Self::Thing) -> Self::Thing {
        held.clone()
    }

    /// Returns whether changing `from` to `to` makes the thing again: by default, never.
    fn replaces(_from: &Self::Thing, _to: &Self::Thing) -> bool {
        false
    }

    /// Lists what `account` holds of the kind that `stated` may name or the locket made, each
    /// with whether it carries the locket's mark.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where `stated` is no thing the account can hold, or the account refuses
    /// the read; [`Error::Retry`] where the account cannot answer now.
    async fn list(
        account: &Self::Account,
        stated: &[Self::Thing],
    ) -> Result<Vec<Held<Self::Thing>>>;

    /// Makes `thing`, and returns it as the account then holds it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the account refuses it, and [`Error::Retry`] where it cannot
    /// answer now.
    async fn create(account: &Self::Account, thing: &Self::Thing) -> Result<Self::Thing>;

    /// Changes `from`, as the account holds it, to `to`, and returns it as the account then holds
    /// it.
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn update(
        account: &Self::Account,
        from: &Self::Thing,
        to: &Self::Thing,
    ) -> Result<Self::Thing>;

    /// Deletes `from` and makes `to`, and returns it as the account then holds it: by default,
    /// [`Kind::delete`] then [`Kind::create`].
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn replace(
        account: &Self::Account,
        from: &Self::Thing,
        to: &Self::Thing,
    ) -> Result<Self::Thing> {
        Self::delete(account, from).await?;
        Self::create(account, to).await
    }

    /// Deletes `thing`.
    ///
    /// # Errors
    ///
    /// As [`Kind::create`].
    async fn delete(account: &Self::Account, thing: &Self::Thing) -> Result<()>;
}

/// A thing an account holds, and whether the locket marked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held<T> {
    /// The thing.
    pub thing: T,
    /// Whether it carries the locket's mark.
    pub marked: bool,
}

impl<T> Held<T> {
    /// Returns `thing`, marked by the locket.
    pub fn marked(thing: T) -> Held<T> {
        Held {
            thing,
            marked: true,
        }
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
async fn planned<K: Kind>(account: &K::Account, stated: &[K::Thing]) -> Result<Planned<K::Thing>> {
    let listed = K::list(account, stated).await?;
    paired::<K>(stated, listed)
}

/// Returns the plan of `stated` in an account that holds `listed`, with the things it pairs.
fn paired<K: Kind>(stated: &[K::Thing], listed: Vec<Held<K::Thing>>) -> Result<Planned<K::Thing>> {
    let stated: Vec<(Resource, K::Thing)> = stated
        .iter()
        .map(|thing| (K::resource(thing), thing.clone()))
        .collect();
    let unmarked = listed.iter().filter(|held| !held.marked);
    let unmarked: Vec<Resource> = unmarked.map(|held| K::resource(&held.thing)).collect();
    let taken = stated.iter().find_map(|(resource, _)| {
        unmarked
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
    let held: Vec<(Resource, K::Thing)> = listed
        .into_iter()
        .filter(|held| held.marked)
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
pub async fn plan<K: Kind>(account: &K::Account, stated: &[K::Thing]) -> Result<Vec<Change>> {
    Ok(planned::<K>(account, stated).await?.changes)
}

/// Returns the changes that make an account that holds `listed` of the kind `K` hold `stated`:
/// the [`diff`] of the things stated and those the locket marked, each held one read as the
/// stated one of its name reads it, an update its kind makes again a replacement.
///
/// # Errors
///
/// [`Error::Reject`] where `listed` holds, unmarked, a thing of a stated thing's name.
pub fn changes<K: Kind>(stated: &[K::Thing], listed: Vec<Held<K::Thing>>) -> Result<Vec<Change>> {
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
    stated: &[K::Thing],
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
    planned: &Planned<K::Thing>,
    change: &Change,
) -> Result<Outcome> {
    let made = |made: K::Thing, stated: &K::Thing| {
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

/// Returns the changes that make an account holding `held` of what the locket marked hold
/// `stated`.
///
/// A thing is its kind and its name: a held thing of a stated one's name is updated to it, unless
/// their states are equal, and a held thing of no stated name is deleted. Each stated thing is
/// paired first with a held thing of its name and state, so of several things of one name only
/// those that differ change. The changes follow the order of `stated`, then of `held`.
///
/// # Examples
///
/// ```
/// use locket::schema::provider::{Change, Resource};
///
/// let thing = |name: &str, state: &str| Resource {
///     kind: "setting".into(),
///     name: name.into(),
///     state: state.into(),
/// };
/// let changes = locket_provider::diff(vec![thing("ssl", "strict")], vec![thing("ipv6", "on")]);
/// assert_eq!(
///     changes,
///     [Change::Create(thing("ssl", "strict")), Change::Delete(thing("ipv6", "on"))]
/// );
/// ```
pub fn diff(stated: Vec<Resource>, held: Vec<Resource>) -> Vec<Change> {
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

/// Returns the mark of what a provider makes for the locket `locket`: `locket <id>`, the
/// locket's id in z-base-32 ([`Id::to_z32`]).
///
/// # Examples
///
/// ```
/// use locket::schema::identity::{Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?).id();
/// let mark = locket_provider::mark(&locket);
/// assert_eq!(mark, format!("locket {}", locket.to_z32()));
/// assert!(locket_provider::is_mark(&mark, &locket));
/// # Ok::<(), locket::schema::identity::Error>(())
/// ```
pub fn mark(locket: &Id<Locket>) -> String {
    format!("{MARK}{}", locket.to_z32())
}

/// Returns whether `text` is the mark of the locket `locket`: `locket <id>`, alone or followed
/// by a space and what else it says, whose id in z-base-32 is the locket's.
pub fn is_mark(text: &str, locket: &Id<Locket>) -> bool {
    let Some(marked) = text.strip_prefix(MARK) else {
        return false;
    };
    let id = marked.split_once(' ').map_or(marked, |(id, _)| id);
    Id::<Locket>::from_z32(id).is_ok_and(|id| id == *locket)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Returns the setting `name` whose state is `state`.
    fn setting(name: &str, state: u32) -> Resource {
        Resource {
            kind: "setting".into(),
            name: name.into(),
            state: state.to_string(),
        }
    }

    // A thing stated and not held is created, held and not stated deleted, and held of its name
    // with another state updated; a thing held as stated is left.
    #[test]
    fn a_diff_creates_updates_and_deletes() {
        let changes = diff(
            vec![setting("a", 1), setting("b", 2), setting("c", 3)],
            vec![setting("a", 1), setting("b", 1), setting("d", 4)],
        );
        assert_eq!(
            changes,
            [
                Change::Update(Update {
                    from: setting("b", 1),
                    to: setting("b", 2)
                }),
                Change::Create(setting("c", 3)),
                Change::Delete(setting("d", 4)),
            ]
        );
        assert_eq!(diff(vec![setting("a", 1)], vec![setting("a", 1)]), []);
    }

    // Of several things of one name, a stated thing pairs first with the held thing that agrees,
    // so only the one that differs is updated.
    #[test]
    fn a_diff_pairs_agreeing_things_first() {
        let changes = diff(
            vec![setting("a", 2), setting("a", 1)],
            vec![setting("a", 1), setting("a", 3)],
        );
        assert_eq!(
            changes,
            [Change::Update(Update {
                from: setting("a", 3),
                to: setting("a", 2)
            })]
        );
        let changes = diff(
            vec![setting("a", 1), setting("a", 2)],
            vec![setting("a", 1)],
        );
        assert_eq!(changes, [Change::Create(setting("a", 2))]);
    }

    /// An account in memory: each value by its name, whether the locket marked it, and each
    /// change made.
    #[derive(Default)]
    struct Values {
        held: RefCell<Vec<(String, u32, bool)>>,
        made: RefCell<Vec<String>>,
    }

    /// Values of a name: a value of 0 is refused, of 1 not answered, of 9 replaced.
    struct Value;

    impl Kind for Value {
        type Account = Values;
        type Thing = (String, u32);

        fn resource((name, value): &(String, u32)) -> Resource {
            setting(name, *value)
        }

        fn replaces(_: &(String, u32), (_, to): &(String, u32)) -> bool {
            *to == 9
        }

        async fn list(account: &Values, _: &[(String, u32)]) -> Result<Vec<Held<(String, u32)>>> {
            let held = account.held.borrow();
            let held = held.iter().map(|(name, value, marked)| Held {
                thing: (name.clone(), *value),
                marked: *marked,
            });
            Ok(held.collect())
        }

        async fn create(account: &Values, (name, value): &(String, u32)) -> Result<(String, u32)> {
            match value {
                0 => Err(Error::Reject("refused".into())),
                1 => Err(Error::Retry("busy".into())),
                _ => {
                    account.held.borrow_mut().push((name.clone(), *value, true));
                    account.made.borrow_mut().push(format!("+ {name}"));
                    Ok((name.clone(), *value))
                }
            }
        }

        async fn update(
            account: &Values,
            _: &(String, u32),
            (name, value): &(String, u32),
        ) -> Result<(String, u32)> {
            for held in account.held.borrow_mut().iter_mut() {
                if held.0 == *name {
                    held.1 = *value;
                }
            }
            account.made.borrow_mut().push(format!("~ {name}"));
            Ok((name.clone(), *value))
        }

        async fn delete(account: &Values, (name, _): &(String, u32)) -> Result<()> {
            account.held.borrow_mut().retain(|held| held.0 != *name);
            account.made.borrow_mut().push(format!("- {name}"));
            Ok(())
        }
    }

    fn thing(name: &str, value: u32) -> (String, u32) {
        (name.into(), value)
    }

    /// Returns what `future`, which never waits, resolves to.
    fn ready<T>(future: impl Future<Output = T>) -> T {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match std::pin::pin!(future).poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("the account answers at once"),
        }
    }

    // A stated name the account holds unmarked is refused, and a thing another holds is neither
    // changed nor deleted.
    #[test]
    fn a_plan_refuses_a_stated_name_held_unmarked_and_leaves_what_it_did_not_mark() {
        let account = Values::default();
        account.held.borrow_mut().push(("b".into(), 2, false));
        let refused = ready(plan::<Value>(&account, &[thing("b", 3)]));
        assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
        assert_eq!(ready(plan::<Value>(&account, &[])), Ok(Vec::new()));
    }

    // An update whose stated thing the kind makes again is a replacement.
    #[test]
    fn a_plan_replaces_what_its_kind_makes_again() {
        let account = Values::default();
        account.held.borrow_mut().push(("a".into(), 2, true));
        let planned = ready(plan::<Value>(&account, &[thing("a", 9)]));
        assert_eq!(
            planned,
            Ok(vec![Change::Replace(Update {
                from: setting("a", 2),
                to: setting("a", 9)
            })])
        );
    }

    // An apply makes the consented changes the plan still holds; one it no longer holds is left,
    // one the account refuses fails and the rest are made, and one it cannot answer ends the
    // apply with a retry.
    #[test]
    fn an_apply_makes_what_the_plan_still_holds_and_leaves_the_rest() {
        let account = Values::default();
        account.held.borrow_mut().push(("c".into(), 3, true));
        account.held.borrow_mut().push(("x".into(), 5, false));
        let stated = [thing("a", 0), thing("b", 2)];
        let consented = vec![
            Change::Create(setting("a", 0)),
            Change::Create(setting("b", 2)),
            Change::Delete(setting("c", 3)),
            Change::Delete(setting("x", 5)),
        ];
        let outcomes = ready(apply::<Value>(&account, &stated, &consented));
        let Ok(outcomes) = outcomes else {
            panic!("{outcomes:?}")
        };
        assert_eq!(outcomes[0], Outcome::Failed("refused".into()));
        assert_eq!(outcomes[1], Outcome::Made(setting("b", 2)));
        assert_eq!(outcomes[2], Outcome::Deleted);
        assert!(matches!(outcomes[3], Outcome::Left(_)), "{outcomes:?}");
        assert_eq!(*account.made.borrow(), ["+ b", "- c"]);
        let unanswered = ready(apply::<Value>(
            &account,
            &[thing("d", 1)],
            &[Change::Create(setting("d", 1))],
        ));
        assert!(matches!(unanswered, Err(Error::Retry(_))));
    }

    /// A vendor's grammar of the tests.
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "kebab-case")]
    struct Grammar {
        zone: String,
        machine_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disk: Option<String>,
    }

    // A machine's settings are read in its vendor's grammar, which refuses a field it does not
    // know and text that is no table; they are written as a table of the fields stated, in order,
    // which reads as them again.
    #[test]
    fn settings_are_read_in_their_vendor_s_grammar_and_written_as_a_table() {
        let what = "machine `forge`";
        let stated = r#"{ machine-type = "e2-micro", zone = "us-central1-a" }"#;
        let read: Grammar = table(what, stated).expect("the settings");
        let written = written(&read);
        assert_eq!(
            written,
            r#"{ zone = "us-central1-a", machine-type = "e2-micro" }"#
        );
        assert_eq!(table::<Grammar>(what, &written), Ok(read));
        for refused in [
            r#"{ zone = "a", machine-type = "b", cores = 4 }"#,
            r#"{ zone = "a" }"#,
            r#"zone = "a""#,
            "",
        ] {
            assert!(
                matches!(table::<Grammar>(what, refused), Err(Error::Reject(_))),
                "{refused}"
            );
        }
    }

    /// Returns the id of the locket of RFC 8032's first public key.
    fn locket() -> Id<Locket> {
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .expect("RFC 8032's public key")
    }

    /// Returns the id of the locket of RFC 8032's second public key.
    fn other() -> Id<Locket> {
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
            .parse()
            .expect("RFC 8032's public key")
    }

    #[test]
    fn a_mark_names_the_locket_by_its_id_in_z_base_32() {
        assert_eq!(
            mark(&locket()),
            "locket 47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy"
        );
    }

    // A text is the locket's mark where it is `locket ` and the locket's id, alone or followed
    // by a space and more; another locket's id, a name, or text of another start is not.
    #[test]
    fn a_mark_is_the_locket_s_by_its_id_alone() {
        let id = locket().to_z32();
        assert!(is_mark(&mark(&locket()), &locket()));
        assert!(is_mark(&format!("locket {id} forge"), &locket()));
        assert!(!is_mark(&mark(&other()), &locket()));
        for text in [
            String::new(),
            "locket ".into(),
            "locket home".into(),
            format!("locket {id}x"),
            format!("locket  {id}"),
            id.clone(),
            format!("locket {}", locket()),
        ] {
            assert!(!is_mark(&text, &locket()), "{text}");
        }
    }
}
