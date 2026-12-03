//! [`Kinds`]: a provider's kinds behind one erased interface, which the plan and the apply call.

use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;

use futures_util::future::LocalBoxFuture;
use serde::Serialize;
use serde_json::Value as Json;

use super::apply::Outcome;
use super::kind::{Client, Context, Held, Kind, Known, Provider, Undeclared};
use super::observed::{AccountHeld, Address, Effect, Listed, Stored};
use super::plan::{Change, Difference, Entry, Note};
use super::{Error, bounded};
use crate::http::{Call, Failure};

/// A provider's kinds, in the order they are registered.
pub struct Kinds<P: Provider> {
    ops: Vec<Box<dyn Ops<P>>>,
}

impl<P: Provider> Kinds<P> {
    /// Returns no kinds.
    #[must_use]
    pub fn new() -> Self {
        Kinds { ops: Vec::new() }
    }

    /// Adds kind `K`.
    #[must_use]
    pub fn with<K: Kind<Provider = P>>(mut self) -> Self {
        self.ops.push(Box::new(Op::<K>(PhantomData)));
        self
    }

    /// Returns the kinds in dependency order: each after the kinds it comes after, the others in
    /// the order registered.
    ///
    /// # Errors
    ///
    /// [`Error::Unknown`] if a kind comes after a name no kind has; [`Error::Cycle`] if the kinds
    /// come after one another in a cycle.
    pub(super) fn ordered(self) -> Result<Vec<Box<dyn Ops<P>>>, Error> {
        let names: BTreeSet<&str> = self.ops.iter().map(|ops| ops.name()).collect();
        for ops in &self.ops {
            if let Some(after) = ops.after().iter().find(|after| !names.contains(*after)) {
                return Err(Error::Unknown {
                    provider: P::NAME,
                    kind: ops.name(),
                    after,
                });
            }
        }
        let mut remaining = self.ops;
        let mut ordered: Vec<Box<dyn Ops<P>>> = Vec::with_capacity(remaining.len());
        while !remaining.is_empty() {
            let ready = remaining.iter().position(|ops| {
                ops.after()
                    .iter()
                    .all(|after| ordered.iter().any(|done| done.name() == *after))
            });
            match ready {
                Some(index) => ordered.push(remaining.remove(index)),
                None => {
                    return Err(Error::Cycle {
                        provider: P::NAME,
                        kinds: remaining.iter().map(|ops| ops.name()).collect(),
                    });
                }
            }
        }
        Ok(ordered)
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

/// What one kind's plan decides in one account.
pub(super) struct Planned {
    /// Failures, creations, updates, replacements and pending changes.
    pub(super) forward: Vec<Entry>,
    /// Deletions and retirements.
    pub(super) backward: Vec<Entry>,
    pub(super) notes: Vec<Note>,
    /// How many objects are declared and agree.
    pub(super) unchanged: usize,
}

/// One kind, erased: what the plan and the apply call of it.
pub(super) trait Ops<P: Provider> {
    fn name(&self) -> &'static str;

    fn after(&self) -> &'static [&'static str];

    /// Lists the kind's objects in the account, given the keys `cx` declares.
    fn list<'a>(
        &'a self,
        client: &'a P::Client<'_>,
        cx: &'a Context<'a, P>,
    ) -> LocalBoxFuture<'a, Call<Box<dyn Listed>>>;

    /// Decides the change of each object of the kind, given what the account `held`.
    fn plan(&self, cx: &Context<'_, P>, held: &AccountHeld) -> Result<Planned, Failure>;

    /// Makes the change of `entry`, which this kind planned.
    fn run<'a>(
        &'a self,
        client: &'a P::Client<'_>,
        entry: &'a Entry,
    ) -> LocalBoxFuture<'a, (Vec<Effect>, Outcome)>;
}

/// Returns the plan of kind `K`, whose objects failed to read with `failure`: each object
/// `desired` states fails, and with none stated, a note says the kind was not read.
fn unread<K: Kind>(
    desired: &[(K::Key, Known<K::State>)],
    failure: &Failure,
    address: impl Fn(&K::Key) -> Address,
    note: impl Fn(String) -> Note,
) -> Planned {
    let forward: Vec<Entry> = (desired.iter())
        .map(|(key, _)| {
            let item = Item::<K> {
                key: key.clone(),
                held: None,
                desired: None,
            };
            let change = Change::Failed(failure.clone());
            Entry::new(address(key), change, None, BTreeMap::new(), item)
        })
        .collect();
    let notes = match forward.is_empty() {
        true => vec![note(format!("not read: {failure}"))],
        false => Vec::new(),
    };
    Planned {
        forward,
        backward: Vec::new(),
        notes,
        unchanged: 0,
    }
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
    ) -> LocalBoxFuture<'a, Call<Box<dyn Listed>>> {
        Box::pin(async move {
            let declared = K::desired(cx).unwrap_or_default();
            let listing = bounded(K::LIMIT, K::list(c, &declared)).await?;
            let mut held = BTreeMap::new();
            for object in listing.held {
                let key = object.key.clone();
                if held.insert(key.clone(), object).is_some() {
                    return Err(Failure::Refused(format!("`{key}` is held twice")));
                }
            }
            Ok(Box::new(Stored::<K> {
                held,
                notes: listing.notes,
                failed: listing.failed.into_iter().collect(),
            }) as Box<dyn Listed>)
        })
    }

    fn plan(&self, cx: &Context<'_, K::Provider>, held: &AccountHeld) -> Result<Planned, Failure> {
        let desired = K::desired(cx)
            .map_err(|refused| Failure::Refused(identity::Report::new(&refused).to_string()))?;
        let address = |key: &K::Key| Address::of::<K>(cx.account, key);
        let note = |text: String| Note {
            provider: <K::Provider as Provider>::NAME,
            account: cx.account.to_owned(),
            kind: K::NAME,
            text,
        };
        let stored = match held.stored::<K>() {
            Ok(stored) => stored,
            Err(failure) => return Ok(unread::<K>(&desired, &failure, address, note)),
        };
        let entry = |key: &K::Key, change, held: Option<&Held<K>>, desired: Option<K::State>| {
            let effect = match (&change, held) {
                (Change::Update(_) | Change::Replace(_) | Change::Retire, Some(held)) => {
                    K::effect(key, &held.state, desired.as_ref())
                }
                (Change::Delete, Some(held)) => K::effect(key, &held.state, None),
                _ => None,
            };
            let shown = match (&change, held, &desired) {
                (Change::Delete, Some(held), _) => fields(&held.state),
                (_, _, Some(desired)) => fields(desired),
                _ => BTreeMap::new(),
            };
            Entry::new(
                address(key),
                change,
                effect,
                shown,
                Item::<K> {
                    key: key.clone(),
                    held: held.cloned(),
                    desired,
                },
            )
        };
        let mut planned = Planned {
            forward: Vec::new(),
            backward: Vec::new(),
            notes: (stored.notes.iter().cloned())
                .chain(K::notes(cx))
                .map(&note)
                .collect(),
            unchanged: 0,
        };
        for (key, failure) in &stored.failed {
            planned
                .forward
                .push(entry(key, Change::Failed(failure.clone()), None, None));
        }

        let mut declared = BTreeSet::new();
        for (key, known) in desired {
            if !declared.insert(key.clone()) {
                return Err(Failure::Refused(format!(
                    "`{}/{key}` is declared twice",
                    K::NAME
                )));
            }
            if stored.failed.contains_key(&key) {
                continue;
            }
            let held = stored.held.get(&key);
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
                    if K::replaces(&held.state, &state) {
                        (Change::Replace(differences), Some(state))
                    } else {
                        (Change::Update(differences), Some(state))
                    }
                }
            };
            planned.forward.push(entry(&key, change, held, state));
        }

        for (key, held) in &stored.held {
            if declared.contains(key) || stored.failed.contains_key(key) {
                continue;
            }
            let (change, state) = match K::UNDECLARED {
                Undeclared::Delete => (Change::Delete, None),
                Undeclared::Retire(retire) => {
                    let retired = retire(&held.state);
                    if retired == held.state {
                        continue;
                    }
                    (Change::Retire, Some(retired))
                }
                Undeclared::Keep => {
                    planned
                        .notes
                        .push(note(format!("`{key}` is held and not declared, and kept")));
                    continue;
                }
            };
            planned.backward.push(entry(key, change, Some(held), state));
        }
        Ok(planned)
    }

    fn run<'a>(
        &'a self,
        c: &'a Client<'_, K>,
        entry: &'a Entry,
    ) -> LocalBoxFuture<'a, (Vec<Effect>, Outcome)> {
        Box::pin(async move {
            let item = entry
                .work
                .downcast_ref::<Item<K>>()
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
    let desired = || {
        item.desired
            .as_ref()
            .expect("a change that sets a state holds it")
    };
    let held = || {
        item.held
            .as_ref()
            .expect("a change of a held object holds it")
    };
    match change {
        Change::Create => put(
            bounded(K::LIMIT, K::create(c, &item.key, desired())).await,
            "created",
        ),
        Change::Update(_) => put(
            bounded(K::LIMIT, K::update(c, held(), desired())).await,
            "updated",
        ),
        Change::Retire => put(
            bounded(K::LIMIT, K::update(c, held(), desired())).await,
            "retired",
        ),
        Change::Delete => {
            let (effects, outcome) = remove::<K>(c, held(), "deleted").await;
            (effects, outcome)
        }
        Change::Replace(_) => {
            let (mut effects, outcome) = remove::<K>(c, held(), "deleted").await;
            if matches!(outcome, Outcome::Failed(_)) {
                return (effects, outcome);
            }
            let (created, outcome) = put(
                bounded(K::LIMIT, K::create(c, &item.key, desired())).await,
                "replaced",
            );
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
async fn remove<K: Kind>(
    c: &Client<'_, K>,
    held: &Held<K>,
    word: &'static str,
) -> (Vec<Effect>, Outcome) {
    let gone = vec![Effect::Remove(held.key.to_string())];
    match bounded(K::LIMIT, K::delete(c, held)).await {
        Ok(()) => (gone, Outcome::Made(word, held.id.clone())),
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
fn differences(held: &impl Serialize, desired: &impl Serialize) -> Vec<Difference> {
    let held = serde_json::to_value(held).unwrap_or_default();
    let desired = serde_json::to_value(desired).unwrap_or_default();
    match (held, desired) {
        (Json::Object(held), Json::Object(desired)) => {
            let fields: BTreeSet<&String> = held.keys().chain(desired.keys()).collect();
            fields
                .into_iter()
                .filter(|field| held.get(*field) != desired.get(*field))
                .map(|field| Difference {
                    field: field.clone(),
                    held: held.get(field).cloned().unwrap_or_default(),
                    declared: desired.get(field).cloned().unwrap_or_default(),
                })
                .collect()
        }
        (held, desired) if held != desired => vec![Difference {
            field: String::from("value"),
            held,
            declared: desired,
        }],
        _ => Vec::new(),
    }
}
