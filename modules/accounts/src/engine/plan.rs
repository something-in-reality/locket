//! [`plan`]: the decision, made by one pure function from what the accounts declare and what
//! they hold, of each object's [`Change`].

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;

use super::accounts::Accounts;
use super::observed::{Address, Observed};
use serde_json::Value as Json;

use crate::http::Failure;

/// What the apply does with one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// Declared and not held: created.
    Create,
    /// Declared and held, with these differences: set in place.
    Update(Vec<Difference>),
    /// Declared and held, with these differences, one of which needs a new object: deleted, then
    /// created.
    Replace(Vec<Difference>),
    /// Held and not declared: deleted.
    Delete,
    /// Held and not declared, and its kind retires it: updated to its retired state.
    Retire,
    /// Declared with a state known once the object at the address exists: made after it.
    Pending(Address),
    /// Failed to read, cannot be made, or waits on what failed to read: nothing of its kind or a
    /// kind after it in its account is changed once it fails.
    Failed(Failure),
}

/// One object's change.
pub(crate) struct Entry {
    /// The object.
    pub(crate) address: Address,
    /// What is done with it.
    pub(crate) change: Change,
    /// What the change does beyond setting the object's fields, as its kind says.
    pub(crate) effect: Option<&'static str>,
    /// The object's fields: those it is deleted with, or those the change sets.
    pub(crate) fields: BTreeMap<String, Json>,
    /// The kind's item that makes the change.
    pub(super) work: Box<dyn Any + Send + Sync>,
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("address", &self.address)
            .field("change", &self.change)
            .field("effect", &self.effect)
            .finish_non_exhaustive()
    }
}

/// What a provider says of an account's objects, or of what its declaration leaves unmet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Note {
    /// The provider's name.
    pub(crate) provider: &'static str,
    /// The account.
    pub(crate) account: String,
    /// The kind it is of.
    pub(crate) kind: &'static str,
    /// What it says.
    pub(crate) text: String,
}

impl fmt::Display for Note {
    /// Writes `<provider>/<account> <kind>: <text>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{} {}: {}",
            self.provider, self.account, self.kind, self.text
        )
    }
}

/// An account that could not be planned: it could not be read, or its file is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Failed {
    /// The provider's name.
    pub(crate) provider: &'static str,
    /// The account.
    pub(crate) account: String,
    /// Why.
    pub(crate) failure: Failure,
}

/// The changes of every account, in the order they are made.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// The changes: each account's in the order it makes them, the accounts by provider and name.
    pub(crate) entries: Vec<Entry>,
    /// The accounts that could not be planned, which have no entry.
    pub(crate) failed: Vec<Failed>,
    /// What the providers say, the objects kept, and what a declaration leaves unmet.
    pub(crate) notes: Vec<Note>,
    /// How many objects are declared and agree.
    pub(crate) unchanged: usize,
}

impl Plan {
    /// Adds `other`'s entries, failures, notes and unchanged objects to the plan's.
    pub(super) fn extend(&mut self, other: Plan) {
        self.entries.extend(other.entries);
        self.failed.extend(other.failed);
        self.notes.extend(other.notes);
        self.unchanged += other.unchanged;
    }
}

impl Entry {
    /// Returns the change as the provider interface states it: the object's address, and what
    /// the owner reads of it, each on a line of its own. A new or deleted object's fields, each
    /// `<field>: <value>`, a field that is none left out, as is a record's mark; each field that
    /// changes, `<field>: <held> -> <declared>`; what a pending object waits on; then
    /// `from <host>` of a record a host requires, or `from the locket`, as its mark says; then
    /// what the change does beyond setting the fields.
    ///
    /// A retirement is an update, and a pending object a creation.
    ///
    /// # Panics
    ///
    /// For a failed entry, which no plan holds as a change.
    pub(crate) fn change(&self) -> provider::Change {
        let mark = (self.fields.get("comment"))
            .and_then(Json::as_str)
            .and_then(crate::mark::marked);
        let fields = || {
            (self.fields.iter())
                .filter(|(field, value)| {
                    !value.is_null() && (*field != "comment" || mark.is_none())
                })
                .map(|(field, value)| format!("{field}: {}", text(value)))
                .collect::<Vec<_>>()
        };
        let (action, mut lines) = match &self.change {
            Change::Create => (provider::Action::Create, fields()),
            Change::Delete => (provider::Action::Delete, fields()),
            Change::Update(differences) => (provider::Action::Update, shown(differences)),
            Change::Replace(differences) => (provider::Action::Replace, shown(differences)),
            Change::Retire => (provider::Action::Update, vec![String::from("retired")]),
            Change::Pending(awaited) => (
                provider::Action::Create,
                vec![format!("waits on {awaited}")],
            ),
            Change::Failed(_) => unreachable!("a failed entry is no change"),
        };
        lines.extend(mark.map(|(_, host)| match host {
            Some(host) => format!("from {host}"),
            None => String::from("from the locket"),
        }));
        lines.extend(self.effect.map(str::to_owned));
        provider::Change {
            action,
            object: self.address.to_string(),
            differences: lines,
        }
    }
}

/// Returns each of `differences` as a line.
fn shown(differences: &[Difference]) -> Vec<String> {
    differences.iter().map(ToString::to_string).collect()
}

/// Returns the plan of `accounts` against `observed`.
///
/// An account's kinds are in dependency order: creations, updates and replacements in it, then
/// deletions and retirements in the reverse. An account `observed` does not hold, or holds as
/// unread, or whose file is refused, is [`Failed`] and has no entry.
#[must_use]
pub(crate) fn plan(accounts: &Accounts<'_>, observed: &Observed) -> Plan {
    let mut plan = Plan::default();
    for account in accounts.iter() {
        match account.plan(accounts, observed) {
            Ok(planned) => plan.extend(planned),
            Err(failure) => plan.failed.push(Failed {
                provider: account.provider(),
                account: account.name().to_owned(),
                failure,
            }),
        }
    }
    plan
}

/// Returns `value` as a line shows it: a string as itself, null as `none`, any other value as
/// JSON.
#[must_use]
pub(crate) fn text(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Null => String::from("none"),
        value => value.to_string(),
    }
}

/// A declared field whose held value differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Difference {
    /// The field.
    pub(crate) field: String,
    /// What the account holds; null when it holds none.
    pub(crate) held: Json,
    /// What the declaration states.
    pub(crate) declared: Json,
}

impl fmt::Display for Difference {
    /// Writes `<field>: <held> -> <declared>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} -> {}",
            self.field,
            text(&self.held),
            text(&self.declared)
        )
    }
}
