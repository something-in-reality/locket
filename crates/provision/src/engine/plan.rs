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
pub enum Change {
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
pub struct Entry {
    /// The object.
    pub address: Address,
    /// What is done with it.
    pub change: Change,
    /// What the change does beyond setting the object's fields, as its kind says.
    pub effect: Option<&'static str>,
    /// The object's fields: those it is deleted with, or those the change sets.
    pub fields: BTreeMap<String, Json>,
    /// The kind's item that makes the change.
    pub(super) work: Box<dyn Any>,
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
pub struct Note {
    /// The provider's name.
    pub provider: &'static str,
    /// The account.
    pub account: String,
    /// The kind it is of.
    pub kind: &'static str,
    /// What it says.
    pub text: String,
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
pub struct Failed {
    /// The provider's name.
    pub provider: &'static str,
    /// The account.
    pub account: String,
    /// Why.
    pub failure: Failure,
}

/// The changes of every account, in the order they are made.
#[derive(Debug, Default)]
pub struct Plan {
    /// The changes: each account's in the order it makes them, the accounts by provider and name.
    pub entries: Vec<Entry>,
    /// The accounts that could not be planned, which have no entry.
    pub failed: Vec<Failed>,
    /// What the providers say, the objects kept, and what a declaration leaves unmet.
    pub notes: Vec<Note>,
    /// How many objects are declared and agree.
    pub unchanged: usize,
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

#[cfg(any(test, feature = "test-utils"))]
impl Entry {
    /// Returns the entry of `change` of the object at `address`, with `effect` and `fields`, as a
    /// caller's test states it.
    #[must_use]
    pub fn shown(
        address: Address,
        change: Change,
        effect: Option<&'static str>,
        fields: BTreeMap<String, Json>,
    ) -> Entry {
        Entry {
            address,
            change,
            effect,
            fields,
            work: Box::new(()),
        }
    }
}

/// Returns the plan of `accounts` against `observed`.
///
/// An account's kinds are in dependency order: creations, updates and replacements in it, then
/// deletions and retirements in the reverse. An account `observed` does not hold, or holds as
/// unread, or whose file is refused, is [`Failed`] and has no entry.
#[must_use]
pub fn plan(accounts: &Accounts<'_>, observed: &Observed) -> Plan {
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
pub fn text(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Null => String::from("none"),
        value => value.to_string(),
    }
}

/// A declared field whose held value differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// The field.
    pub field: String,
    /// What the account holds; null when it holds none.
    pub held: Json,
    /// What the declaration states.
    pub declared: Json,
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
