//! [`observe`] and [`apply`]: the calls the engine makes of the providers.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use futures_util::future::{LocalBoxFuture, join_all};
use futures_util::stream::{FuturesUnordered, StreamExt as _};

use super::accounts::Accounts;
use super::observed::{Address, Effect, Observed};
use super::plan::{Change, Entry, Plan};
use crate::http::Failure;

/// Reads what every account holds: the accounts together, each account's kinds in order.
pub async fn observe(accounts: &Accounts<'_>) -> Observed {
    let read = join_all(accounts.iter().map(|account| async move {
        (
            account.provider(),
            account.name().to_owned(),
            account.observe(accounts).await,
        )
    }))
    .await;
    let mut observed = Observed::default();
    for (provider, account, held) in read {
        observed.insert(provider, account, held);
    }
    observed
}

/// An account of a provider, by name.
type Key = (&'static str, String);

/// The kinds of each account a change of failed.
type Stopped = BTreeMap<Key, BTreeSet<&'static str>>;

/// Returns whether the change of `address` waits on a change that failed: one of its account,
/// of its kind or a kind it comes after.
fn stops(accounts: &Accounts<'_>, stopped: &Stopped, address: &Address) -> bool {
    let key = (address.provider, address.account.clone());
    let account = accounts.find(address.provider, &address.account);
    (stopped.get(&key).into_iter().flatten())
        .any(|failed| account.is_none_or(|account| account.follows(address.kind, failed)))
}

/// Why a change that waits on a failed one is not made.
const STOPPED: &str = "an earlier change it waits on failed";

/// Makes the changes of `shown`, a plan the owner saw, and returns what the accounts then hold.
///
/// The accounts are read and planned again, and only a change that is the one `shown` holds for
/// its object is made: one the new plan fails is reported failed, any other [`Outcome::Left`] as
/// changed since the plan, and a change the new plan no longer holds as agreeing since, or
/// failed with its account's read. The
/// accounts go on together, each making its changes in order. A change that fails, or that the
/// plan holds [`Change::Failed`], stops the account's later changes of its kind and of each kind
/// that comes after it ([`Kind::AFTER`](super::Kind::AFTER)), reported [`Outcome::Left`]; the
/// account's other changes and the other accounts go on. A change made is checked against
/// a plan of what its account then holds: a difference left fails it as [`Failure::Kept`]. A
/// [`Change::Pending`] is made once a later plan no longer shows it waiting. Each change is
/// reported as it finishes.
pub async fn apply(
    accounts: &Accounts<'_>,
    shown: &Plan,
    mut report: impl FnMut(&Address, &Outcome),
) -> Observed {
    let plan = super::plan(accounts, &observe(accounts).await);
    let mut observed = plan.observed.clone();
    let mut stopped = Stopped::new();
    let mut waiting = BTreeMap::new();
    let mut ready = Vec::new();
    for entry in &plan.entries {
        let key = (entry.address.provider, entry.address.account.clone());
        let seen = (shown.entries.iter())
            .any(|shown| shown.address == entry.address && shown.change == entry.change);
        match &entry.change {
            Change::Failed(failure) => {
                report(&entry.address, &Outcome::Failed(failure.clone()));
                stopped.entry(key).or_default().insert(entry.address.kind);
            }
            _ if !seen => report(
                &entry.address,
                &Outcome::Left(String::from("changed since the plan")),
            ),
            Change::Pending(awaited) => {
                waiting.insert(entry.address.clone(), awaited.clone());
            }
            _ => ready.push(entry),
        }
    }
    for gone in (shown.entries.iter()).filter(|shown| {
        !plan
            .entries
            .iter()
            .any(|entry| entry.address == shown.address)
    }) {
        let address = &gone.address;
        let unread = (plan.failed.iter()).find(|failed| {
            failed.provider == address.provider && failed.account == address.account
        });
        let outcome = match unread {
            Some(failed) => Outcome::Failed(failed.failure.clone()),
            None => Outcome::Left(String::from("agrees since the plan")),
        };
        report(address, &outcome);
    }
    execute(accounts, ready, &mut observed, &mut stopped, &mut report).await;

    while !waiting.is_empty() {
        let later = super::plan(accounts, &observed);
        let mut ready = Vec::new();
        waiting.retain(|address, awaited| {
            if stops(accounts, &stopped, address) {
                report(address, &Outcome::Left(String::from(STOPPED)));
                return false;
            }
            match later.entries.iter().find(|entry| entry.address == *address) {
                Some(Entry {
                    change: Change::Pending(now),
                    ..
                }) => {
                    *awaited = now.clone();
                    true
                }
                Some(entry) => {
                    ready.push(entry);
                    false
                }
                None => false,
            }
        });
        if ready.is_empty() {
            break;
        }
        execute(accounts, ready, &mut observed, &mut stopped, &mut report).await;
    }
    for (address, awaited) in waiting {
        report(&address, &Outcome::Left(format!("waits on {awaited}")));
    }
    observed
}

/// One change finished: the account, the entry, what it changed and how it ended.
type Done<'a> = (Key, &'a Entry, Vec<Effect>, Outcome);

/// Makes `entries`, each account's in order and the accounts together, and records what they
/// changed in `observed`. The kind of each change that fails is added to `stopped`.
async fn execute<'a>(
    accounts: &'a Accounts<'_>,
    entries: Vec<&'a Entry>,
    observed: &mut Observed,
    stopped: &mut Stopped,
    report: &mut impl FnMut(&Address, &Outcome),
) {
    let mut queues: BTreeMap<Key, VecDeque<&'a Entry>> = BTreeMap::new();
    for entry in entries {
        let key = (entry.address.provider, entry.address.account.clone());
        queues.entry(key).or_default().push_back(entry);
    }
    let mut running: FuturesUnordered<LocalBoxFuture<'a, Done<'a>>> = FuturesUnordered::new();
    let start =
        |running: &FuturesUnordered<LocalBoxFuture<'a, Done<'a>>>, key: Key, entry: &'a Entry| {
            let account = accounts.find(entry.address.provider, &entry.address.account);
            running.push(Box::pin(async move {
                let (effects, outcome) = match account {
                    Some(account) => account.run(entry).await,
                    None => (
                        Vec::new(),
                        Outcome::Failed(Failure::Refused(String::from("the account is not held"))),
                    ),
                };
                (key, entry, effects, outcome)
            }));
        };
    for (key, queue) in &mut queues {
        if let Some(entry) = next(accounts, queue, stopped, report) {
            start(&running, key.clone(), entry);
        }
    }
    while let Some((key, entry, effects, mut outcome)) = running.next().await {
        for effect in effects {
            observed.apply(&entry.address, effect);
        }
        if let Outcome::Made(..) = outcome
            && let Some(account) = accounts.find(entry.address.provider, &entry.address.account)
            && let Some(failure) = account.check(accounts, entry, observed)
        {
            outcome = Outcome::Failed(failure);
        }
        report(&entry.address, &outcome);
        let queue = queues
            .get_mut(&key)
            .expect("a running change has its account's queue");
        if matches!(outcome, Outcome::Failed(_)) {
            stopped
                .entry(key.clone())
                .or_default()
                .insert(entry.address.kind);
        }
        if let Some(entry) = next(accounts, queue, stopped, report) {
            start(&running, key, entry);
        }
    }
}

/// Returns the first change of `queue` that waits on no failed change of `stopped`, reporting
/// each it passes [`Outcome::Left`].
fn next<'a>(
    accounts: &Accounts<'_>,
    queue: &mut VecDeque<&'a Entry>,
    stopped: &Stopped,
    report: &mut impl FnMut(&Address, &Outcome),
) -> Option<&'a Entry> {
    while let Some(entry) = queue.pop_front() {
        if !stops(accounts, stopped, &entry.address) {
            return Some(entry);
        }
        report(&entry.address, &Outcome::Left(String::from(STOPPED)));
    }
    None
}

/// What the apply did with one object, as it reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Made: `created`, `updated`, `replaced`, `deleted` or `retired`, with the provider's id of
    /// the object.
    Made(&'static str, String),
    /// Left as held, with why.
    Left(String),
    /// Found absent, its deletion already made, with what says so.
    Absent(String),
    /// Failed, with why.
    Failed(Failure),
}

impl fmt::Display for Outcome {
    /// Writes its word, then its detail: `created <id>`, `left <why>`, `absent <why>`,
    /// `failed <failure>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Made(word, detail) => write!(f, "{word} {detail}"),
            Outcome::Left(why) => write!(f, "left {why}"),
            Outcome::Absent(why) => write!(f, "absent {why}"),
            Outcome::Failed(failure) => write!(f, "failed {failure}"),
        }
    }
}
