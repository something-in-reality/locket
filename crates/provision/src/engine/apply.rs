//! [`observe`] and [`apply`]: the calls the engine makes of the providers.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use futures_util::future::{LocalBoxFuture, join_all};
use futures_util::stream::{FuturesUnordered, StreamExt as _};

use super::accounts::Accounts;
use super::observed::{Address, Effect, Observed};
use super::plan::{Change, Entry, Plan};
use crate::Outcome;
use crate::http::Failure;

/// Reads what every account holds: the accounts together, each account's kinds in order.
pub async fn observe(accounts: &Accounts) -> Observed {
    let read = join_all(accounts.iter().map(|account| async move {
        (
            account.provider(),
            account.name().to_owned(),
            account.observe().await,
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

/// Makes the changes of `plan`, and returns what the accounts then hold.
///
/// The accounts go on together, each making its changes in order. An account stops at its first
/// change that fails: the failure is that change's [`Outcome`], the account's later changes are
/// reported [`Outcome::Left`], and the other accounts are not affected. A [`Change::Pending`]
/// is made once a later plan, of what the accounts then hold, no longer shows it waiting. Each
/// change is reported as it finishes.
pub async fn apply(
    accounts: &Accounts,
    plan: &Plan,
    mut report: impl FnMut(&Address, &Outcome),
) -> Observed {
    let mut observed = plan.observed.clone();
    let mut stopped = BTreeSet::new();
    let (waiting, ready): (Vec<&Entry>, Vec<&Entry>) = plan
        .entries
        .iter()
        .partition(|entry| matches!(entry.change, Change::Pending(_)));
    let mut waiting: BTreeMap<Address, Address> = waiting
        .into_iter()
        .filter_map(|entry| match &entry.change {
            Change::Pending(awaited) => Some((entry.address.clone(), awaited.clone())),
            _ => None,
        })
        .collect();
    execute(accounts, ready, &mut observed, &mut stopped, &mut report).await;

    while !waiting.is_empty() {
        let later = super::plan(accounts, &observed);
        let mut ready = Vec::new();
        waiting.retain(|address, awaited| {
            let account = (address.provider, address.account.clone());
            if stopped.contains(&account) {
                report(
                    address,
                    &Outcome::Left(String::from("an earlier change of the account failed")),
                );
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
/// changed in `observed`. An account that fails is added to `stopped`.
async fn execute<'a>(
    accounts: &'a Accounts,
    entries: Vec<&'a Entry>,
    observed: &mut Observed,
    stopped: &mut BTreeSet<Key>,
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
        if stopped.contains(key) {
            for entry in queue.drain(..) {
                report(
                    &entry.address,
                    &Outcome::Left(String::from("an earlier change of the account failed")),
                );
            }
        } else if let Some(entry) = queue.pop_front() {
            start(&running, key.clone(), entry);
        }
    }
    while let Some((key, entry, effects, outcome)) = running.next().await {
        for effect in effects {
            observed.apply(&entry.address, effect);
        }
        report(&entry.address, &outcome);
        let queue = queues
            .get_mut(&key)
            .expect("a running change has its account's queue");
        if matches!(outcome, Outcome::Failed(_)) {
            stopped.insert(key);
            for entry in queue.drain(..) {
                report(
                    &entry.address,
                    &Outcome::Left(String::from("an earlier change of the account failed")),
                );
            }
        } else if let Some(next) = queue.pop_front() {
            start(&running, key, next);
        }
    }
}
