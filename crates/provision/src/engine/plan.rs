//! [`plan`]: the decision, made by one pure function from what the accounts declare and what
//! they hold, of each object's [`Change`]; and [`render`], the plan as text.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;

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

impl Change {
    /// Returns the change's word.
    #[must_use]
    pub fn word(&self) -> &'static str {
        match self {
            Change::Create => "create",
            Change::Update(_) => "update",
            Change::Replace(_) => "replace",
            Change::Delete => "delete",
            Change::Retire => "retire",
            Change::Pending(_) => "pending",
            Change::Failed(_) => "failed",
        }
    }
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

impl Entry {
    pub(super) fn new(
        address: Address,
        change: Change,
        effect: Option<&'static str>,
        fields: BTreeMap<String, Json>,
        work: impl Any,
    ) -> Entry {
        Entry {
            address,
            change,
            effect,
            fields,
            work: Box::new(work),
        }
    }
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
#[derive(Debug)]
pub struct Plan {
    pub(super) entries: Vec<Entry>,
    pub(super) failed: Vec<Failed>,
    pub(super) notes: Vec<Note>,
    pub(super) unchanged: usize,
    pub(super) observed: Observed,
}

impl Plan {
    /// Returns the changes: each account's in the order it makes them, the accounts by provider
    /// and name.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Returns the accounts that could not be planned, which have no entry.
    #[must_use]
    pub fn failed(&self) -> &[Failed] {
        &self.failed
    }

    /// Returns what the providers say, the objects kept, and what a declaration leaves unmet.
    #[must_use]
    pub fn notes(&self) -> &[Note] {
        &self.notes
    }

    /// Returns how many objects are declared and agree.
    #[must_use]
    pub fn unchanged(&self) -> usize {
        self.unchanged
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl Plan {
    /// Returns the plan of `entries`, the accounts `failed`, `notes` and `unchanged` objects
    /// agreeing, as a caller's test states it. Its entries make no change.
    #[must_use]
    pub fn of(
        entries: Vec<Entry>,
        failed: Vec<Failed>,
        notes: Vec<Note>,
        unchanged: usize,
    ) -> Plan {
        Plan {
            entries,
            failed,
            notes,
            unchanged,
            observed: Observed::default(),
        }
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
        Entry::new(address, change, effect, fields, ())
    }
}

/// Returns the plan of `accounts` against `observed`.
///
/// An account's kinds are in dependency order: creations, updates and replacements in it, then
/// deletions and retirements in the reverse. An account `observed` does not hold, or holds as
/// unread, or whose file is refused, is [`Failed`] and has no entry.
#[must_use]
pub fn plan(accounts: &Accounts<'_>, observed: &Observed) -> Plan {
    let mut plan = Plan {
        entries: Vec::new(),
        failed: Vec::new(),
        notes: Vec::new(),
        unchanged: 0,
        observed: observed.clone(),
    };
    for account in accounts.iter() {
        match account.plan(accounts, observed) {
            Ok(planned) => {
                plan.entries.extend(planned.entries);
                plan.notes.extend(planned.notes);
                plan.unchanged += planned.unchanged;
            }
            Err(failure) => plan.failed.push(Failed {
                provider: account.provider(),
                account: account.name().to_owned(),
                failure,
            }),
        }
    }
    plan
}

/// Returns `plan` as text: a line for each change, each account that could not be planned, and
/// each note.
#[must_use]
pub fn render(plan: &Plan) -> String {
    let mut text = String::new();
    for entry in &plan.entries {
        let _ = write!(text, "{} {}", entry.address, entry.change.word());
        match &entry.change {
            Change::Update(differences) | Change::Replace(differences) => {
                let shown: Vec<String> = differences.iter().map(ToString::to_string).collect();
                let _ = write!(text, " {}", shown.join(", "));
            }
            Change::Pending(awaited) => {
                let _ = write!(text, " {awaited}");
            }
            Change::Failed(failure) => {
                let _ = write!(text, " {failure}");
            }
            Change::Create | Change::Delete | Change::Retire => {}
        }
        if let Some(effect) = entry.effect {
            let _ = write!(text, " ({effect})");
        }
        text.push('\n');
    }
    for failed in &plan.failed {
        let _ = writeln!(
            text,
            "{}/{} failed {}",
            failed.provider, failed.account, failed.failure
        );
    }
    for note in &plan.notes {
        let _ = writeln!(text, "note {note}");
    }
    text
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
