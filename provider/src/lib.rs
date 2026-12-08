//! What locket's providers share.
//!
//! A provider exports a resource's interface for one vendor account. A plan reads the account and
//! returns the [`Change`]s that make it hold what is stated, changing nothing; an apply makes
//! exactly the changes a plan returned. [`Account`] is the account as a provider reaches it, and
//! [`apply`] makes a plan's changes in it, one [`Outcome`] each.
//!
//! A provider marks what it makes with the locket's [`mark`], and changes or deletes nothing that
//! lacks it. A plan is a pure function of what is stated and what was read: [`diff`] of what is
//! stated and what the account holds that the provider marked, refused by [`unmarked`] where the
//! account holds, unmarked, a thing of a stated resource's name.
//!
//! [`http`] sends a vendor's API its requests through `wasi:http`, a refusal the vendor may clear
//! answered [`Error::Retry`] and any other [`Error::Reject`]. [`image`] reads a machine's image,
//! decompressed, from the directory the setting [`image::IMAGES`] names, and [`disk`] writes a
//! host's credential where its machine reads it.

use std::collections::BTreeMap;

use locket::provider::{Change, Outcome};
use locket::{Error, Result};
use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{Descriptor, ErrorCode};

pub mod disk;
pub mod http;
pub mod image;

/// A vendor's account as a provider reaches it, holding resources `R`.
#[allow(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Account<R> {
    /// Reads what the account holds and returns the changes that make it hold `stated`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where `stated` is no resource the account can hold, the account holds
    /// one of its names unmarked, or the account refuses a read; [`Error::Retry`] where the
    /// account cannot answer now.
    async fn plan(&self, stated: Vec<R>) -> Result<Vec<Change<R>>>;

    /// Makes `change`, and returns its outcome.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the account refuses the change, and [`Error::Retry`] where it
    /// cannot answer now.
    async fn apply(&self, change: Change<R>) -> Result<Outcome<R>>;
}

/// Makes `changes` in `account`, in order, and returns the outcome of each.
///
/// A change the account refuses is [`Outcome::Failed`], with the account's reason, and the
/// changes after it are still made.
///
/// # Errors
///
/// [`Error::Retry`] where the account cannot answer a change now: the changes before it are
/// made, and a new plan holds the rest.
pub async fn apply<R>(
    account: &impl Account<R>,
    changes: Vec<Change<R>>,
) -> Result<Vec<Outcome<R>>> {
    let mut outcomes = Vec::with_capacity(changes.len());
    for change in changes {
        outcomes.push(match account.apply(change).await {
            Ok(outcome) => outcome,
            Err(Error::Reject(reason)) => Outcome::Failed(reason),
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
pub fn diff<R, K: PartialEq>(
    stated: Vec<R>,
    held: Vec<R>,
    key: impl Fn(&R) -> K,
    agrees: impl Fn(&R, &R) -> bool,
) -> Vec<Change<R>> {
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
            Some(from) => Change::Update { from, to },
            None => Change::Create(to),
        });
    }
    changes.extend(held.into_iter().flatten().map(Change::Delete));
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

/// Returns whether `held` holds each of `stated`'s settings at its stated value.
pub fn holds(held: &BTreeMap<String, String>, stated: &BTreeMap<String, String>) -> bool {
    stated
        .iter()
        .all(|(name, value)| held.get(name) == Some(value))
}

/// Checks that each of `settings`, the settings of `what`, is one of `names`.
///
/// # Errors
///
/// [`Error::Reject`] naming the first setting that is not.
pub fn known(settings: &BTreeMap<String, String>, names: &[&str], what: &str) -> Result<()> {
    match settings.keys().find(|name| !names.contains(&name.as_str())) {
        Some(name) => Err(Error::Reject(format!("unknown setting `{name}` of {what}"))),
        None => Ok(()),
    }
}

/// Returns the mark of what a provider makes for the locket `locket`: `locket <name>`.
pub fn mark(locket: &str) -> String {
    format!("locket {locket}")
}

/// Returns the directory at `path` the component is granted.
///
/// # Errors
///
/// [`Error::Reject`] where no directory is granted at `path`.
pub fn directory(path: &str) -> Result<Descriptor> {
    preopens::get_directories()
        .into_iter()
        .find(|(_, granted)| granted == path)
        .map(|(directory, _)| directory)
        .ok_or_else(|| Error::Reject(format!("no directory is granted at `{path}`")))
}

/// Returns the error of a filesystem operation, `action`, that failed with `code`: refused
/// where the grant does not allow it, and to be tried again otherwise.
pub fn failed(action: &str, code: ErrorCode) -> Error {
    match code {
        ErrorCode::Access | ErrorCode::NotPermitted | ErrorCode::ReadOnly => {
            Error::Reject(format!("{action}: {code:?}"))
        }
        code => Error::Retry(format!("{action}: {code:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value of a key and a number.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Value(&'static str, u32);

    fn plan(stated: &[Value], held: &[Value]) -> Vec<Change<Value>> {
        diff(
            stated.to_vec(),
            held.to_vec(),
            |value| value.0,
            |held, stated| held == stated,
        )
    }

    /// An account whose changes of a value of 0 are refused, of 1 not answered, and of any
    /// other made.
    struct Values;

    impl Account<Value> for Values {
        async fn plan(&self, _: Vec<Value>) -> Result<Vec<Change<Value>>> {
            Ok(Vec::new())
        }

        async fn apply(&self, change: Change<Value>) -> Result<Outcome<Value>> {
            match change {
                Change::Create(Value(_, 0)) => Err(Error::Reject("refused".into())),
                Change::Create(Value(_, 1)) => Err(Error::Retry("busy".into())),
                Change::Create(value) | Change::Update { to: value, .. } => {
                    Ok(Outcome::Made(value))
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
            &[Value("a", 1), Value("b", 2), Value("c", 3)],
            &[Value("a", 1), Value("b", 1), Value("d", 4)],
        );
        assert_eq!(
            changes,
            [
                Change::Update {
                    from: Value("b", 1),
                    to: Value("b", 2)
                },
                Change::Create(Value("c", 3)),
                Change::Delete(Value("d", 4)),
            ]
        );
        assert_eq!(plan(&[Value("a", 1)], &[Value("a", 1)]), []);
    }

    // Of several values of one key, a stated value pairs first with the held value that agrees,
    // so only the one that differs is updated.
    #[test]
    fn a_plan_pairs_agreeing_values_first() {
        let changes = plan(
            &[Value("a", 2), Value("a", 1)],
            &[Value("a", 1), Value("a", 3)],
        );
        assert_eq!(
            changes,
            [Change::Update {
                from: Value("a", 3),
                to: Value("a", 2)
            }]
        );
        let changes = plan(&[Value("a", 1), Value("a", 2)], &[Value("a", 1)]);
        assert_eq!(changes, [Change::Create(Value("a", 2))]);
    }

    #[test]
    fn a_stated_name_held_unmarked_is_refused() {
        let stated = [Value("a", 1), Value("b", 2)];
        let held = |value: &Value| (value.0 == "b").then(|| format!("value `{}`", value.0));
        assert!(matches!(unmarked(&stated, held), Err(Error::Reject(_))));
        assert_eq!(unmarked(&stated, |_| None), Ok(()));
    }

    // A refused change fails and the rest are made; one the account cannot answer ends the apply
    // with a retry.
    #[test]
    fn an_apply_fails_a_refused_change_and_retries_an_unanswered_one() {
        let changes = vec![
            Change::Create(Value("a", 0)),
            Change::Create(Value("b", 2)),
            Change::Delete(Value("c", 3)),
        ];
        let outcomes = ready(apply(&Values, changes));
        assert_eq!(
            outcomes,
            Ok(vec![
                Outcome::Failed("refused".into()),
                Outcome::Made(Value("b", 2)),
                Outcome::Deleted
            ])
        );
        let unanswered = vec![Change::Create(Value("a", 1)), Change::Create(Value("b", 2))];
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

    #[test]
    fn settings_are_held_and_known() {
        let held = BTreeMap::from([("a".into(), "1".into()), ("b".into(), "2".into())]);
        assert!(holds(&held, &BTreeMap::from([("a".into(), "1".into())])));
        assert!(!holds(&held, &BTreeMap::from([("a".into(), "2".into())])));
        assert!(!holds(&held, &BTreeMap::from([("c".into(), "1".into())])));
        assert_eq!(known(&held, &["a", "b"], "bucket `x`"), Ok(()));
        assert!(matches!(
            known(&held, &["a"], "bucket `x`"),
            Err(Error::Reject(_))
        ));
    }

    #[test]
    fn a_mark_names_the_locket() {
        assert_eq!(mark("home"), "locket home");
    }
}
