//! [`observe`] and [`apply`]: the calls the engine makes of the providers.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use futures_util::future::{BoxFuture, join_all};
use futures_util::stream::{FuturesUnordered, StreamExt as _};

use super::accounts::Accounts;
use super::observed::{Address, Effect, Observed};
use super::plan::{Change, Entry, Failed};
use crate::http::{Failure, Refusal};

/// Reads what every account holds: the accounts together, each account's kinds in order.
pub(crate) async fn observe(accounts: &Accounts<'_>) -> Observed {
    let read = join_all(accounts.iter().map(|account| account.observe(accounts))).await;
    let mut observed = Observed::default();
    for (account, held) in accounts.iter().zip(read) {
        observed.insert(account.provider(), account.name().to_owned(), held);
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

/// Makes the changes the owner saw, those `shown` holds, and returns what the accounts then hold
/// and the accounts that could not be read again, none of whose changes is made.
///
/// The accounts are read and planned again; a change is made only where `shown` holds the new
/// plan's entry, and any other is reported. The accounts go on together, each in order, the
/// changes of one kind made at once ([`execute`]). A failed change stops its account's changes
/// yet to start of its kind and of each kind after it ([`Kind::AFTER`](super::Kind::AFTER)). A change made is checked against a new plan: a
/// difference left fails it as [`Failure::Kept`]. A [`Change::Pending`] is made once a later plan
/// no longer shows it waiting. Each change is reported as it finishes.
pub(crate) async fn apply(
    accounts: &Accounts<'_>,
    shown: impl Fn(&Entry) -> bool,
    mut report: impl FnMut(&Address, &Outcome),
) -> (Observed, Vec<Failed>) {
    let mut observed = observe(accounts).await;
    let plan = super::plan(accounts, &observed);
    let mut stopped = Stopped::new();
    let mut waiting = BTreeMap::new();
    let mut ready = Vec::new();
    for entry in &plan.entries {
        let key = (entry.address.provider, entry.address.account.clone());
        let seen = shown(entry);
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
    (observed, plan.failed)
}

/// One change finished: the account, the entry, what it changed and how it ended.
type Done<'a> = (Key, &'a Entry, Vec<Effect>, Outcome);

/// An account's changes yet to start, and those running, at most `width`: of one kind, all
/// creations, updates and replacements or all deletions and retirements.
struct Queue<'a> {
    waiting: VecDeque<&'a Entry>,
    running: usize,
    width: usize,
    batch: Option<Batch>,
}

/// What changes run together: a kind, and whether they remove their objects.
type Batch = (&'static str, bool);

/// Returns the batch `entry` runs in.
fn batch(entry: &Entry) -> Batch {
    let removes = matches!(entry.change, Change::Delete | Change::Retire);
    (entry.address.kind, removes)
}

/// Makes `entries` and records what they changed in `observed`. The accounts go on together; an
/// account's changes run in its order, those of one batch at once up to its provider's width
/// ([`Provider::WIDTH`](super::Provider::WIDTH)), each batch once the one before it has ended. The kind of each change that fails is added to `stopped`.
async fn execute<'a>(
    accounts: &'a Accounts<'_>,
    entries: Vec<&'a Entry>,
    observed: &mut Observed,
    stopped: &mut Stopped,
    report: &mut impl FnMut(&Address, &Outcome),
) {
    let mut queues: BTreeMap<Key, Queue<'a>> = BTreeMap::new();
    for entry in entries {
        let key = (entry.address.provider, entry.address.account.clone());
        let account = accounts.find(entry.address.provider, &entry.address.account);
        let queue = queues.entry(key).or_insert_with(|| Queue {
            waiting: VecDeque::new(),
            running: 0,
            width: account.map_or(1, |account| account.width()),
            batch: None,
        });
        queue.waiting.push_back(entry);
    }
    let mut running: FuturesUnordered<BoxFuture<'a, Done<'a>>> = FuturesUnordered::new();
    let start = |running: &FuturesUnordered<BoxFuture<'a, Done<'a>>>,
                 key: Key,
                 entry: &'a Entry| {
        let account = accounts.find(entry.address.provider, &entry.address.account);
        running.push(Box::pin(async move {
            let (effects, outcome) = match account {
                Some(account) => account.run(entry).await,
                None => (
                    Vec::new(),
                    Outcome::Failed(Failure::Refused(Refusal::NoAccount {
                        account: format!("{}/{}", entry.address.provider, entry.address.account),
                    })),
                ),
            };
            (key, entry, effects, outcome)
        }));
    };
    for (key, queue) in &mut queues {
        for entry in ready(accounts, queue, stopped, report) {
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
        queue.running -= 1;
        if matches!(outcome, Outcome::Failed(_)) {
            stopped
                .entry(key.clone())
                .or_default()
                .insert(entry.address.kind);
        }
        for entry in ready(accounts, queue, stopped, report) {
            start(&running, key.clone(), entry);
        }
    }
}

/// Takes from `queue` the changes that start now: those of its running batch, or of the next
/// batch once none runs, up to its width running; each change that waits on a failed one of
/// `stopped` is passed, reported [`Outcome::Left`].
fn ready<'a>(
    accounts: &Accounts<'_>,
    queue: &mut Queue<'a>,
    stopped: &Stopped,
    report: &mut impl FnMut(&Address, &Outcome),
) -> Vec<&'a Entry> {
    let mut ready = Vec::new();
    while queue.running < queue.width
        && let Some(&entry) = queue.waiting.front()
    {
        if queue.running > 0 && queue.batch != Some(batch(entry)) {
            break;
        }
        queue.waiting.pop_front();
        if stops(accounts, stopped, &entry.address) {
            report(&entry.address, &Outcome::Left(String::from(STOPPED)));
            continue;
        }
        queue.batch = Some(batch(entry));
        queue.running += 1;
        ready.push(entry);
    }
    ready
}

/// What the apply did with one object, as it reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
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
            Outcome::Failed(failure) => write!(f, "failed {}", identity::Report::new(failure)),
        }
    }
}
