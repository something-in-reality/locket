//! [`Kinds`]: a provider's kinds behind one erased interface, which the plan and the apply call.

use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::Value as Json;

use super::apply::Outcome;
use super::bounded;
use super::kind::{Client, Context, Held, Kind, Known, Provider, Undeclared};
use super::observed::{AccountHeld, Address, Effect, Listed, Stored};
use super::plan::{Change, Difference, Entry, Note, Plan};
use crate::http::{Call, Cause, Failure, Refusal};

/// A provider's kinds, in dependency order: each registered after the kinds it comes after.
pub(crate) struct Kinds<P: Provider> {
    pub(super) ops: Vec<Box<dyn Ops<P>>>,
}

impl<P: Provider> Kinds<P> {
    /// Returns no kinds.
    #[must_use]
    pub(crate) fn new() -> Self {
        Kinds { ops: Vec::new() }
    }

    /// Adds kind `K`.
    ///
    /// # Panics
    ///
    /// If `K` comes after a kind not yet added.
    #[must_use]
    pub(crate) fn with<K: Kind<Provider = P>>(mut self) -> Self {
        for after in K::AFTER {
            assert!(
                self.ops.iter().any(|ops| ops.name() == *after),
                "`{}` of `{}` comes after `{after}`, which is not added before it",
                K::NAME,
                P::NAME,
            );
        }
        self.ops.push(Box::new(Op::<K>(PhantomData)));
        self
    }
}

impl<P: Provider> Default for Kinds<P> {
    fn default() -> Self {
        Kinds::new()
    }
}

impl<P: Provider> std::fmt::Debug for Kinds<P> {
    /// Writes the kinds' names.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.ops.iter().map(|ops| ops.name()))
            .finish()
    }
}

/// One kind, erased: what the plan and the apply call of it.
pub(super) trait Ops<P: Provider>: Send + Sync {
    fn name(&self) -> &'static str;

    fn after(&self) -> &'static [&'static str];

    /// Lists the kind's objects in the account, given the keys `cx` declares.
    fn list<'a>(
        &'a self,
        client: &'a P::Client<'_>,
        cx: &'a Context<'a, P>,
    ) -> BoxFuture<'a, Call<Box<dyn Listed>>>;

    /// Decides the change of each object of the kind, given what the account `held`: the
    /// forward changes, and the deletions and retirements.
    fn plan(&self, cx: &Context<'_, P>, held: &AccountHeld) -> Result<(Plan, Vec<Entry>), Failure>;

    /// Makes the change of `entry`, which this kind planned.
    fn run<'a>(
        &'a self,
        client: &'a P::Client<'_>,
        entry: &'a Entry,
    ) -> BoxFuture<'a, (Vec<Effect>, Outcome)>;
}

/// [`Ops`] of kind `K`.
struct Op<K>(PhantomData<fn() -> K>);

/// What an [`Entry`] of kind `K` holds to make its change.
struct Item<K: Kind> {
    key: K::Key,
    /// The object held, for a change of one.
    held: Option<Held<K>>,
    /// The state to create, set, or retire to.
    desired: Option<K::State>,
}

impl<K: Kind> Ops<K::Provider> for Op<K> {
    fn name(&self) -> &'static str {
        K::NAME
    }

    fn after(&self) -> &'static [&'static str] {
        K::AFTER
    }

    fn list<'a>(
        &'a self,
        c: &'a Client<'_, K>,
        cx: &'a Context<'a, K::Provider>,
    ) -> BoxFuture<'a, Call<Box<dyn Listed>>> {
        Box::pin(async move {
            let declared = K::desired(cx).unwrap_or_default();
            let listing = bounded(K::LIMIT, K::list(c, &declared)).await?;
            let mut held = BTreeMap::new();
            for object in listing.held {
                let key = object.key.clone();
                if held.insert(key.clone(), object).is_some() {
                    return Err(Failure::Refused(Refusal::HeldTwice {
                        kind: K::NAME,
                        key: key.to_string(),
                    }));
                }
            }
            Ok(Box::new(Stored::<K> {
                held,
                notes: listing.notes,
                failed: listing.failed.into_iter().collect(),
                foreign: listing.foreign.into_iter().collect(),
            }) as Box<dyn Listed>)
        })
    }

    fn plan(
        &self,
        cx: &Context<'_, K::Provider>,
        held: &AccountHeld,
    ) -> Result<(Plan, Vec<Entry>), Failure> {
        let desired = K::desired(cx).map_err(|refused| {
            Failure::Refused(Refusal::Declared {
                kind: K::NAME,
                source: Cause::new(refused.0),
            })
        })?;
        let note = |text: String| Note {
            provider: <K::Provider as Provider>::NAME,
            account: cx.account.to_owned(),
            kind: K::NAME,
            text,
        };
        let entry =
            |key: &K::Key, change: Change, held: Option<&Held<K>>, desired: Option<K::State>| {
                let effect = match (&change, held) {
                    (
                        Change::Update(_) | Change::Replace(_) | Change::Retire | Change::Delete,
                        Some(held),
                    ) => K::effect(key, &held.state, desired.as_ref()),
                    _ => None,
                };
                let fields = match (&change, held, &desired) {
                    (Change::Delete, Some(held), _) => fields(&held.state),
                    (_, _, Some(desired)) => fields(desired),
                    _ => BTreeMap::new(),
                };
                Entry {
                    address: Address::of::<K>(cx.account, key),
                    change,
                    effect,
                    fields,
                    work: Box::new(Item::<K> {
                        key: key.clone(),
                        held: held.cloned(),
                        desired,
                    }),
                }
            };
        let mut planned = Plan::default();
        let stored = match held.stored::<K>() {
            Ok(stored) => stored,
            Err(failure) => {
                planned.entries = (desired.iter())
                    .map(|(key, _)| entry(key, Change::Failed(failure.clone()), None, None))
                    .collect();
                if planned.entries.is_empty() {
                    planned.notes.push(note(format!(
                        "not read: {}",
                        identity::Report::new(&failure)
                    )));
                }
                return Ok((planned, Vec::new()));
            }
        };
        let mut matched: Vec<Held<K>> = stored.held.values().cloned().collect();
        K::matched(&mut matched, &desired);
        let held: BTreeMap<K::Key, Held<K>> = (matched.into_iter())
            .map(|held| (held.key.clone(), held))
            .collect();
        planned.notes = (stored.notes.iter().cloned())
            .chain(K::notes(cx))
            .map(&note)
            .collect();
        for (key, failure) in &stored.failed {
            (planned.entries).push(entry(key, Change::Failed(failure.clone()), None, None));
        }

        let mut declared = BTreeSet::new();
        for (key, known) in desired {
            if !declared.insert(key.clone()) {
                return Err(Failure::Refused(Refusal::DeclaredTwice {
                    kind: K::NAME,
                    key: key.to_string(),
                }));
            }
            if stored.failed.contains_key(&key) {
                continue;
            }
            if let Some(owner) = stored.foreign.get(&key) {
                let refused = Failure::Refused(Refusal::Foreign {
                    key: key.to_string(),
                    owner: owner.clone(),
                });
                (planned.entries).push(entry(&key, Change::Failed(refused), None, None));
                continue;
            }
            let held = held.get(&key);
            let (change, state) = match (known, held) {
                (Known::After(awaited), _) => match cx.observed.unread(&awaited) {
                    Some(failure) => (Change::Failed(failure), None),
                    None => (Change::Pending(awaited), None),
                },
                (Known::Now(state), None) => (Change::Create, Some(state)),
                (Known::Now(state), Some(held)) if held.state == state => {
                    planned.unchanged += 1;
                    continue;
                }
                (Known::Now(state), Some(held)) => {
                    let differences = differences(&held.state, &state);
                    match K::replaces(&held.state, &state) {
                        true => (Change::Replace(differences), Some(state)),
                        false => (Change::Update(differences), Some(state)),
                    }
                }
            };
            planned.entries.push(entry(&key, change, held, state));
        }

        let mut backward = Vec::new();
        for (key, held) in &held {
            if declared.contains(key) || stored.failed.contains_key(key) {
                continue;
            }
            let (change, state) = match K::UNDECLARED {
                Undeclared::Delete => (Change::Delete, None),
                Undeclared::Retire(retire) if retire(&held.state) != held.state => {
                    (Change::Retire, Some(retire(&held.state)))
                }
                Undeclared::Retire(_) => continue,
                Undeclared::Keep => {
                    let kept = format!("`{key}` is held and not declared, and kept");
                    planned.notes.push(note(kept));
                    continue;
                }
            };
            backward.push(entry(key, change, Some(held), state));
        }
        Ok((planned, backward))
    }

    fn run<'a>(
        &'a self,
        c: &'a Client<'_, K>,
        entry: &'a Entry,
    ) -> BoxFuture<'a, (Vec<Effect>, Outcome)> {
        Box::pin(async move {
            let item = (entry.work.downcast_ref::<Item<K>>())
                .expect("an entry holds the item of the kind that planned it");
            run::<K>(c, &entry.change, item).await
        })
    }
}

/// Makes `change` of the object of `item`.
async fn run<K: Kind>(
    c: &Client<'_, K>,
    change: &Change,
    item: &Item<K>,
) -> (Vec<Effect>, Outcome) {
    let desired = || (item.desired.as_ref()).expect("a change that sets a state holds it");
    let held = || (item.held.as_ref()).expect("a change of a held object holds it");
    let create = || bounded(K::LIMIT, K::create(c, &item.key, desired()));
    let update = || bounded(K::LIMIT, K::update(c, held(), desired()));
    match change {
        Change::Create => put(create().await, "created"),
        Change::Update(_) => put(update().await, "updated"),
        Change::Retire => put(update().await, "retired"),
        Change::Delete => remove::<K>(c, held()).await,
        Change::Replace(_) => {
            let (mut effects, outcome) = remove::<K>(c, held()).await;
            if matches!(outcome, Outcome::Failed(_)) || !K::RECREATES {
                return (effects, outcome);
            }
            let (created, outcome) = put(create().await, "replaced");
            effects.extend(created);
            (effects, outcome)
        }
        Change::Pending(awaited) => (Vec::new(), Outcome::Left(format!("waits on {awaited}"))),
        Change::Failed(failure) => (Vec::new(), Outcome::Failed(failure.clone())),
    }
}

/// Returns the effect and the outcome of a call that returned `object`.
fn put<K: Kind>(object: Call<Held<K>>, word: &'static str) -> (Vec<Effect>, Outcome) {
    match object {
        Ok(object) => {
            let id = object.id.clone();
            (vec![Effect::Put(Box::new(object))], Outcome::Made(word, id))
        }
        Err(failure) => (Vec::new(), Outcome::Failed(failure)),
    }
}

/// Deletes `held`: an object the provider holds none of is already gone.
async fn remove<K: Kind>(c: &Client<'_, K>, held: &Held<K>) -> (Vec<Effect>, Outcome) {
    let gone = vec![Effect::Remove(held.key.to_string())];
    match bounded(K::LIMIT, K::delete(c, held)).await {
        Ok(()) => (gone, Outcome::Made("deleted", held.id.clone())),
        Err(Failure::Absent(why)) => (gone, Outcome::Absent(why)),
        Err(failure) => (Vec::new(), Outcome::Failed(failure)),
    }
}

/// Returns `state`'s fields, as it serialises: each member of an object, or `value`.
fn fields(state: &impl Serialize) -> BTreeMap<String, Json> {
    match serde_json::to_value(state).unwrap_or_default() {
        Json::Object(members) => members.into_iter().collect(),
        value => BTreeMap::from([(String::from("value"), value)]),
    }
}

/// Returns the fields of `desired` that differ from `held`, by their serialisation.
pub(crate) fn differences(held: &impl Serialize, desired: &impl Serialize) -> Vec<Difference> {
    let (held, desired) = (fields(held), fields(desired));
    let names: BTreeSet<&String> = held.keys().chain(desired.keys()).collect();
    (names.into_iter())
        .filter(|field| held.get(*field) != desired.get(*field))
        .map(|field| Difference {
            field: field.clone(),
            held: held.get(field).cloned().unwrap_or_default(),
            declared: desired.get(field).cloned().unwrap_or_default(),
        })
        .collect()
}
