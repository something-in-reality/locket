//! What locket's providers share.
//!
//! A provider exports a resource's interface for one vendor account. A plan reads the account and
//! returns the changes that make it hold what is stated, changing nothing; an apply makes exactly
//! the changes a plan returned. A [`Resource`] is the value of one of those interfaces,
//! `locket:machine`, `locket:dns`, `locket:bucket` or `locket:account`, with its package's
//! `change` and `outcome`.
//! [`Account`] is the account as a provider reaches it, and [`apply`] makes a plan's changes in
//! it, one outcome each.
//!
//! A provider marks what it makes with the locket's [`mark`], `locket <id>` with the locket's id
//! in z-base-32, and changes or deletes nothing that lacks it: [`is_mark`] tells the locket's
//! mark, alone or followed by more, from another's. A label holds the id alone. A plan is a pure
//! function of what is stated and what was read: [`diff`] of what is stated and what the account
//! holds that the provider marked, refused by [`unmarked`] where the account holds, unmarked, a
//! thing of a stated resource's name. A bucket's settings are pairs of
//! a name and a value: [`setting`] reads one, [`known`] checks their names, and [`holds`]
//! compares what is held with what is stated. A machine's settings are a TOML inline table in
//! its vendor's grammar: [`settings`] reads them as the vendor's type, and [`written`] writes
//! that type as a table again.
//!
//! A provider sends a vendor's API its requests through `locket::http`. [`image`] reads a
//! machine's image, decompressed, from the directory the setting [`image::IMAGES`] names, and
//! [`disk`] writes a host's credential where its machine reads it. [`account`] holds an account
//! to its file: the things the file states, each a state in JSON compared as the file states it.

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::{account as accounts, bucket, dns, machine};
use locket::schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub mod account;
pub mod disk;
pub mod image;

/// The text a mark starts with, before the locket's id.
const MARK: &str = "locket ";

/// A value of a provider's interface, and the change and outcome of its package: a machine, a
/// DNS record, a bucket, or a thing an account's file states.
pub trait Resource: Sized {
    /// The package's `change`.
    type Change;

    /// The package's `outcome`.
    type Outcome;

    /// Returns the change that makes `self`.
    fn create(self) -> Self::Change;

    /// Returns the change of `from`, as the account holds it, to `to`.
    fn update(from: Self, to: Self) -> Self::Change;

    /// Returns the change that removes `self`.
    fn delete(self) -> Self::Change;

    /// Returns the outcome of a change that failed, and why.
    fn failed(reason: String) -> Self::Outcome;
}

/// Implements [`Resource`] for the value of a package of `schema::provider`.
macro_rules! resource {
    ($package:ident :: $resource:ident) => {
        impl Resource for $package::$resource {
            type Change = $package::Change;
            type Outcome = $package::Outcome;

            fn create(self) -> $package::Change {
                $package::Change::Create(self)
            }

            fn update(from: Self, to: Self) -> $package::Change {
                $package::Change::Update($package::Update { from, to })
            }

            fn delete(self) -> $package::Change {
                $package::Change::Delete(self)
            }

            fn failed(reason: String) -> $package::Outcome {
                $package::Outcome::Failed(reason)
            }
        }
    };
}

resource!(machine::Machine);
resource!(dns::Record);
resource!(bucket::Bucket);
resource!(accounts::Resource);

/// A vendor's account as a provider reaches it, holding resources `R`.
#[allow(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Account<R: Resource> {
    /// Reads what the account holds and returns the changes that make it hold `stated`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where `stated` is no resource the account can hold, the account holds
    /// one of its names unmarked, or the account refuses a read; [`Error::Retry`] where the
    /// account cannot answer now.
    async fn plan(&self, stated: Vec<R>) -> Result<Vec<R::Change>>;

    /// Makes `change`, and returns its outcome.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the account refuses the change, and [`Error::Retry`] where it
    /// cannot answer now.
    async fn apply(&self, change: R::Change) -> Result<R::Outcome>;
}

/// Makes `changes` in `account`, in order, and returns the outcome of each.
///
/// A change the account refuses is [`Resource::failed`], with the account's reason, and the
/// changes after it are still made.
///
/// # Errors
///
/// [`Error::Retry`] where the account cannot answer a change now: the changes before it are
/// made, and a new plan holds the rest.
pub async fn apply<R: Resource>(
    account: &impl Account<R>,
    changes: Vec<R::Change>,
) -> Result<Vec<R::Outcome>> {
    let mut outcomes = Vec::with_capacity(changes.len());
    for change in changes {
        outcomes.push(match account.apply(change).await {
            Ok(outcome) => outcome,
            Err(Error::Reject(reason)) => R::failed(reason),
            Err(retry @ Error::Retry(_)) => return Err(retry),
        });
    }
    Ok(outcomes)
}

/// Returns the changes that make an account that holds `held` of what the provider marked hold
/// `stated`.
///
/// `key` names the resource a value is: a held value of the key of a stated one is updated to
/// it, unless `agrees(held, stated)`, and a held value of no stated key is deleted. Each stated
/// value is paired first with a held value of its key that agrees, so of several values of one
/// key only those that differ change. The changes follow the order of `stated`, then of `held`.
pub fn diff<R: Resource, K: PartialEq>(
    stated: Vec<R>,
    held: Vec<R>,
    key: impl Fn(&R) -> K,
    agrees: impl Fn(&R, &R) -> bool,
) -> Vec<R::Change> {
    let mut held: Vec<Option<R>> = held.into_iter().map(Some).collect();
    let mut unpaired = Vec::new();
    for stated in stated {
        let agreeing = held.iter_mut().find(|held| {
            held.as_ref()
                .is_some_and(|held| key(held) == key(&stated) && agrees(held, &stated))
        });
        match agreeing {
            Some(held) => *held = None,
            None => unpaired.push(stated),
        }
    }
    let mut changes = Vec::new();
    for to in unpaired {
        let from = held
            .iter_mut()
            .find(|held| held.as_ref().is_some_and(|held| key(held) == key(&to)))
            .and_then(Option::take);
        changes.push(match from {
            Some(from) => R::update(from, to),
            None => to.create(),
        });
    }
    changes.extend(held.into_iter().flatten().map(R::delete));
    changes
}

/// Checks that the account holds, unmarked, nothing of the name of any of `stated`.
///
/// `held` returns what the account holds unmarked of a stated resource's name, as a person
/// names it (`record \`www.example.org A\``), or `None`. A provider adopts nothing it did not
/// mark.
///
/// # Errors
///
/// [`Error::Reject`] naming the first such thing.
pub fn unmarked<R>(stated: &[R], held: impl Fn(&R) -> Option<String>) -> Result<()> {
    match stated.iter().find_map(held) {
        Some(thing) => Err(Error::Reject(format!(
            "{thing} is held and was not made by this locket"
        ))),
        None => Ok(()),
    }
}

/// Returns the value of the setting `name` of `settings`, or `None` where they state none.
pub fn setting<'a>(settings: &'a [(String, String)], name: &str) -> Option<&'a str> {
    settings
        .iter()
        .find_map(|(setting, value)| (setting == name).then_some(value.as_str()))
}

/// Returns whether `held` holds each of `stated`'s settings at its stated value.
pub fn holds(held: &[(String, String)], stated: &[(String, String)]) -> bool {
    stated
        .iter()
        .all(|(name, value)| setting(held, name) == Some(value.as_str()))
}

/// Checks that each of `settings`, the settings of `what`, is one of `names`.
///
/// # Errors
///
/// [`Error::Reject`] naming the first setting that is not.
pub fn known(settings: &[(String, String)], names: &[&str], what: &str) -> Result<()> {
    match settings
        .iter()
        .find(|(name, _)| !names.contains(&name.as_str()))
    {
        Some((name, _)) => Err(Error::Reject(format!("unknown setting `{name}` of {what}"))),
        None => Ok(()),
    }
}

/// Returns the settings of `machine`, the TOML inline table its `settings` holds, read as its
/// vendor's grammar `T`.
///
/// # Errors
///
/// [`Error::Reject`] naming the machine and what the grammar refuses: text that is no TOML
/// inline table, a field `T` does not know, or a value it does not parse.
///
/// # Examples
///
/// ```
/// use locket::schema::provider::machine::{Machine, Platform, Ports};
///
/// #[derive(serde::Deserialize)]
/// #[serde(deny_unknown_fields)]
/// struct Settings {
///     zone: String,
/// }
///
/// let mut forge = Machine {
///     host: "forge".into(),
///     platform: Platform::Aarch64Linux,
///     settings: r#"{ zone = "us-central1-a" }"#.into(),
///     image: "aarch64-linux.raw.zst".into(),
///     credential: Vec::new(),
///     addresses: Vec::new(),
///     ports: Ports { tcp: Vec::new(), udp: Vec::new() },
/// };
/// let settings: Settings = locket_provider::settings(&forge)?;
/// assert_eq!(settings.zone, "us-central1-a");
/// forge.settings = r#"{ zone = "us-central1-a", cores = 4 }"#.into();
/// assert!(locket_provider::settings::<Settings>(&forge).is_err());
/// # Ok::<(), locket::schema::Error>(())
/// ```
pub fn settings<T: DeserializeOwned>(machine: &machine::Machine) -> Result<T> {
    let refused = |error: toml::de::Error| {
        Error::Reject(format!(
            "invalid settings of machine `{}`: {}",
            machine.host,
            error.message()
        ))
    };
    let table = toml::de::ValueDeserializer::parse(&machine.settings).map_err(refused)?;
    T::deserialize(table).map_err(refused)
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
    use locket::schema::provider::dns::{Change, Kind, Outcome, Record, Update};

    use super::*;

    /// Returns the record of the name `name` whose value is `value`.
    fn value(name: &str, value: u32) -> Record {
        Record {
            name: name.into(),
            kind: Kind::Txt,
            value: value.to_string(),
        }
    }

    fn plan(stated: &[Record], held: &[Record]) -> Vec<Change> {
        diff(
            stated.to_vec(),
            held.to_vec(),
            |record| record.name.clone(),
            |held, stated| held == stated,
        )
    }

    /// An account whose changes of a value of 0 are refused, of 1 not answered, and of any
    /// other made.
    struct Values;

    impl Account<Record> for Values {
        async fn plan(&self, _: Vec<Record>) -> Result<Vec<Change>> {
            Ok(Vec::new())
        }

        async fn apply(&self, change: Change) -> Result<Outcome> {
            match change {
                Change::Create(record) if record.value == "0" => {
                    Err(Error::Reject("refused".into()))
                }
                Change::Create(record) if record.value == "1" => Err(Error::Retry("busy".into())),
                Change::Create(record) | Change::Update(Update { to: record, .. }) => {
                    Ok(Outcome::Made(record))
                }
                Change::Delete(_) => Ok(Outcome::Deleted),
            }
        }
    }

    // A value stated and not held is created, held and not stated deleted, and held of its key
    // with another number updated; a value held as stated is left.
    #[test]
    fn a_plan_creates_updates_and_deletes() {
        let changes = plan(
            &[value("a", 1), value("b", 2), value("c", 3)],
            &[value("a", 1), value("b", 1), value("d", 4)],
        );
        assert_eq!(
            changes,
            [
                Change::Update(Update {
                    from: value("b", 1),
                    to: value("b", 2)
                }),
                Change::Create(value("c", 3)),
                Change::Delete(value("d", 4)),
            ]
        );
        assert_eq!(plan(&[value("a", 1)], &[value("a", 1)]), []);
    }

    // Of several values of one key, a stated value pairs first with the held value that agrees,
    // so only the one that differs is updated.
    #[test]
    fn a_plan_pairs_agreeing_values_first() {
        let changes = plan(
            &[value("a", 2), value("a", 1)],
            &[value("a", 1), value("a", 3)],
        );
        assert_eq!(
            changes,
            [Change::Update(Update {
                from: value("a", 3),
                to: value("a", 2)
            })]
        );
        let changes = plan(&[value("a", 1), value("a", 2)], &[value("a", 1)]);
        assert_eq!(changes, [Change::Create(value("a", 2))]);
    }

    #[test]
    fn a_stated_name_held_unmarked_is_refused() {
        let stated = [value("a", 1), value("b", 2)];
        let held =
            |record: &Record| (record.name == "b").then(|| format!("value `{}`", record.name));
        assert!(matches!(unmarked(&stated, held), Err(Error::Reject(_))));
        assert_eq!(unmarked(&stated, |_| None), Ok(()));
    }

    // A refused change fails and the rest are made; one the account cannot answer ends the apply
    // with a retry.
    #[test]
    fn an_apply_fails_a_refused_change_and_retries_an_unanswered_one() {
        let changes = vec![
            Change::Create(value("a", 0)),
            Change::Create(value("b", 2)),
            Change::Delete(value("c", 3)),
        ];
        let outcomes = ready(apply(&Values, changes));
        assert_eq!(
            outcomes,
            Ok(vec![
                Outcome::Failed("refused".into()),
                Outcome::Made(value("b", 2)),
                Outcome::Deleted
            ])
        );
        let unanswered = vec![Change::Create(value("a", 1)), Change::Create(value("b", 2))];
        let outcomes = ready(apply(&Values, unanswered));
        assert!(matches!(outcomes, Err(Error::Retry(_))));
    }

    /// Returns what `future`, which never waits, resolves to.
    fn ready<T>(future: impl Future<Output = T>) -> T {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match std::pin::pin!(future).poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("the account answers at once"),
        }
    }

    /// Returns `pairs` as settings.
    fn settings(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|&(name, value)| (name.into(), value.into()))
            .collect()
    }

    #[test]
    fn settings_are_read_held_and_known() {
        let held = settings(&[("a", "1"), ("b", "2")]);
        assert_eq!(setting(&held, "b"), Some("2"));
        assert_eq!(setting(&held, "c"), None);
        assert!(holds(&held, &settings(&[("a", "1")])));
        assert!(!holds(&held, &settings(&[("a", "2")])));
        assert!(!holds(&held, &settings(&[("c", "1")])));
        assert_eq!(known(&held, &["a", "b"], "bucket `x`"), Ok(()));
        assert!(matches!(
            known(&held, &["a"], "bucket `x`"),
            Err(Error::Reject(_))
        ));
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
    fn a_machine_s_settings_are_read_in_its_vendor_s_grammar_and_written_as_a_table() {
        let machine = |settings: &str| machine::Machine {
            host: "forge".into(),
            platform: machine::Platform::Aarch64Linux,
            settings: settings.into(),
            image: "aarch64-linux.raw.zst".into(),
            credential: Vec::new(),
            addresses: Vec::new(),
            ports: machine::Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        };
        let stated = machine(r#"{ machine-type = "e2-micro", zone = "us-central1-a" }"#);
        let read: Grammar = super::settings(&stated).expect("the settings");
        let written = written(&read);
        assert_eq!(
            written,
            r#"{ zone = "us-central1-a", machine-type = "e2-micro" }"#
        );
        assert_eq!(super::settings::<Grammar>(&machine(&written)), Ok(read));
        for refused in [
            r#"{ zone = "a", machine-type = "b", cores = 4 }"#,
            r#"{ zone = "a" }"#,
            r#"zone = "a""#,
            "",
        ] {
            assert!(
                matches!(
                    super::settings::<Grammar>(&machine(refused)),
                    Err(Error::Reject(_))
                ),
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
