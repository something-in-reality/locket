//! What locket's providers share.
//!
//! A provider handles the package of each [`Resource`] it manages with one [`Account`] per
//! package: [`handle`] answers a [`Request::Plan`] with the account's plan and a
//! [`Request::Apply`] with the outcome of each change. [`diff`] is the plan as a pure function of
//! what is stated and what the account holds of the locket's. [`http`] sends JSON to a vendor's
//! API through `wasi:http`, and [`image`] and [`disk`] write the disk a machine boots.
//!
//! A provider changes only what it made for this locket: what it makes carries the locket's
//! [`mark`], and what it reads of the account is what carries it.

use std::collections::BTreeMap;

use locket::provider::{Change, Outcome, Request, Resource, Response};

pub mod disk;
pub mod http;
pub mod image;

/// Why a request of a vendor's account failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    /// The account did not answer, or answered that it cannot now.
    #[error("{0}")]
    Unanswered(String),
    /// The account refused the request.
    #[error("{0}")]
    Refused(String),
}

impl From<Failure> for locket::Error {
    /// Returns [`Error::Retry`](locket::Error::Retry) for a failure to answer, and
    /// [`Error::Reject`](locket::Error::Reject) for a refusal.
    fn from(failure: Failure) -> locket::Error {
        match failure {
            Failure::Unanswered(message) => locket::Error::Retry(message),
            Failure::Refused(message) => locket::Error::Reject(message),
        }
    }
}

impl From<locket::Error> for Failure {
    /// Returns [`Failure::Unanswered`] for [`Error::Retry`](locket::Error::Retry), and
    /// [`Failure::Refused`] for [`Error::Reject`](locket::Error::Reject).
    fn from(error: locket::Error) -> Failure {
        match error {
            locket::Error::Retry(message) => Failure::Unanswered(message),
            locket::Error::Reject(message) => Failure::Refused(message),
        }
    }
}

/// A vendor's account, as it holds the resources `R`.
#[allow(async_fn_in_trait, reason = "a component's futures stay on its one thread")]
pub trait Account<R: Resource> {
    /// Reads what the account holds and returns the changes that make it hold `stated`.
    ///
    /// # Errors
    ///
    /// [`Failure::Refused`] where `stated` is not a resource the account can hold, or the
    /// account refuses the read.
    async fn plan(&self, stated: Vec<R>) -> Result<Vec<Change<R>>, Failure>;

    /// Makes `change`, and returns its outcome.
    ///
    /// # Errors
    ///
    /// [`Failure::Refused`] where the account refuses the change, and
    /// [`Failure::Unanswered`] where it does not answer.
    async fn apply(&self, change: Change<R>) -> Result<Outcome<R>, Failure>;
}

/// Handles `request` with `account`.
///
/// A change the account refuses is [`Outcome::Failed`], and the changes after it are still
/// made.
///
/// # Errors
///
/// [`Error::Retry`](locket::Error::Retry) where the account does not answer, and
/// [`Error::Reject`](locket::Error::Reject) where it refuses a plan.
pub async fn handle<R: Resource>(
    account: &impl Account<R>,
    request: Request<R>,
) -> locket::Result<Response<R>> {
    match request {
        Request::Plan(stated) => Ok(Response::Planned(account.plan(stated).await?)),
        Request::Apply(changes) => {
            let mut outcomes = Vec::with_capacity(changes.len());
            for change in changes {
                outcomes.push(match account.apply(change).await {
                    Ok(outcome) => outcome,
                    Err(Failure::Refused(message)) => Outcome::Failed(message),
                    Err(failure @ Failure::Unanswered(_)) => return Err(failure.into()),
                });
            }
            Ok(Response::Applied(outcomes))
        }
    }
}

/// Returns the changes that make an account that holds `held` of the locket's hold `stated`.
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
            held.as_ref().is_some_and(|held| key(held) == key(&stated) && agrees(held, &stated))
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

/// Returns whether `held` holds each of `stated`'s settings at its stated value.
pub fn holds(held: &BTreeMap<String, String>, stated: &BTreeMap<String, String>) -> bool {
    stated.iter().all(|(name, value)| held.get(name) == Some(value))
}

/// Checks that each of `settings`, the settings of `what`, is one of `names`.
///
/// # Errors
///
/// [`Failure::Refused`] naming the first setting that is not.
pub fn known(settings: &BTreeMap<String, String>, names: &[&str], what: &str) -> Result<(), Failure> {
    match settings.keys().find(|name| !names.contains(&name.as_str())) {
        Some(name) => Err(Failure::Refused(format!("unknown setting `{name}` of {what}"))),
        None => Ok(()),
    }
}

/// Returns the component's setting `name`, which the kernel gives it through `wasi:config`.
///
/// # Errors
///
/// [`Error::Reject`](locket::Error::Reject) where the component has no such setting, and
/// [`Error::Retry`](locket::Error::Retry) where its settings are unreadable.
pub fn setting(name: &str) -> locket::Result<String> {
    locket::config::get(name)?.ok_or_else(|| locket::Error::Reject(format!("missing setting `{name}`")))
}

/// Returns the mark of what a provider makes for the locket `locket`: `locket <name>`.
pub fn mark(locket: &str) -> String {
    format!("locket {locket}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value of a key and a number.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Value(&'static str, u32);

    fn plan(stated: &[Value], held: &[Value]) -> Vec<Change<Value>> {
        diff(stated.to_vec(), held.to_vec(), |value| value.0, |held, stated| held == stated)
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
                Change::Update { from: Value("b", 1), to: Value("b", 2) },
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
        let changes = plan(&[Value("a", 2), Value("a", 1)], &[Value("a", 1), Value("a", 3)]);
        assert_eq!(changes, [Change::Update { from: Value("a", 3), to: Value("a", 2) }]);
        let changes = plan(&[Value("a", 1), Value("a", 2)], &[Value("a", 1)]);
        assert_eq!(changes, [Change::Create(Value("a", 2))]);
    }

    #[test]
    fn settings_are_held_and_known() {
        let held = BTreeMap::from([("a".into(), "1".into()), ("b".into(), "2".into())]);
        assert!(holds(&held, &BTreeMap::from([("a".into(), "1".into())])));
        assert!(!holds(&held, &BTreeMap::from([("a".into(), "2".into())])));
        assert!(!holds(&held, &BTreeMap::from([("c".into(), "1".into())])));
        assert_eq!(known(&held, &["a", "b"], "bucket `x`"), Ok(()));
        assert_eq!(
            known(&held, &["a"], "bucket `x`"),
            Err(Failure::Refused("unknown setting `b` of bucket `x`".into()))
        );
    }

    #[test]
    fn a_mark_names_the_locket() {
        assert_eq!(mark("home"), "locket home");
    }
}
