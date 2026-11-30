//! [`Plan`]: the decision, made by one pure function from what is declared and what each account
//! holds, of each resource's [`Change`], and the [`Question`]s it asks.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;
use std::slice;

use serde::Serialize;
use serde_json::Value as Json;

use crate::http::Failure;
use crate::kind::{ARCHIVED, Phase};
use crate::resource::{Kind, Provider, Resource};

/// A resource's fields by name: belmont's spelling for a field it defines, and the provider's
/// for the provider's own.
pub(crate) type Fields<V> = BTreeMap<String, V>;

/// Returns `value`'s fields: the members of the object it serializes as.
pub(crate) fn fields(value: &impl Serialize) -> Fields<Json> {
    match serde_json::to_value(value) {
        Ok(Json::Object(object)) => object.into_iter().collect(),
        _ => Fields::new(),
    }
}

/// One resource an account holds, as one list of its kind returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its kind and name.
    pub kind: Kind,
    /// The provider's id of it, unique among the listed resources of its kind.
    pub id: String,
    /// The fields the declaration states, and those the provider assigns, as held.
    pub fields: BTreeMap<String, Json>,
}

/// What each provider's accounts hold, by provider: why its token failed, or by account every
/// resource of the kinds belmont lists, or why the account could not be read.
pub type Held = BTreeMap<Provider, Result<BTreeMap<String, Result<Vec<Listed>, Failure>>, Failure>>;

/// Returns `value` as a line shows it: a string as itself, any other value as JSON.
pub(crate) fn text(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Null => String::from("none"),
        value => value.to_string(),
    }
}

/// Returns `fields` as a line shows them: `<field>: <value>`, joined by commas.
pub(crate) fn shown<'a>(fields: impl IntoIterator<Item = (&'a String, &'a Json)>) -> String {
    fields
        .into_iter()
        .map(|(field, value)| format!("{field}: {}", text(value)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A declared field whose held value differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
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

/// What `apply` does with one resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Declared and held, and every declared field agrees.
    Unchanged,
    /// Declared, and not held: it is created.
    Create,
    /// Declared and held, with declared fields that differ: they are set.
    Update(Vec<Difference>),
    /// Declared and held, with a differing field only a new object takes: once agreed to, it is
    /// deleted, then created.
    Replace(Vec<Difference>),
    /// Held, not declared, and of a kind the provider creates on request: left alone, or deleted
    /// (archived for a repository) once agreed to.
    Undeclared,
    /// Declared, of a kind that exists only with its parent, and not held: its step fails.
    Failed(Failure),
}

/// One resource of the plan and its change, with its declared fields and what its account holds
/// of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The resource.
    pub resource: Resource,
    /// What `apply` does with it.
    pub change: Change,
    /// Its declared fields.
    pub(crate) declared: Option<Fields<Json>>,
    /// What its account holds of it.
    pub(crate) held: Option<Listed>,
}

/// Returns `differences` as a line shows them, joined by commas.
fn joined(differences: &[Difference]) -> String {
    differences
        .iter()
        .map(Difference::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl Entry {
    /// Returns the word of the resource's line: `unchanged`, `new`, `changes`, `undeclared` or
    /// `failed`.
    #[must_use]
    pub fn word(&self) -> &'static str {
        match self.change {
            Change::Unchanged => "unchanged",
            Change::Create => "new",
            Change::Update(_) | Change::Replace(_) => "changes",
            Change::Undeclared => "undeclared",
            Change::Failed(_) => "failed",
        }
    }

    /// Returns the detail of the resource's line: the fields it is created with, the fields that
    /// differ with what the change does, or what an undeclared resource holds.
    #[must_use]
    pub fn detail(&self) -> String {
        let effects = &self.resource.kind.info().effects;
        match &self.change {
            Change::Unchanged => String::new(),
            Change::Create => shown(self.declared.iter().flatten()),
            Change::Update(changed) => match effects.update {
                Some(effect) => format!("{}; {effect}", joined(changed)),
                None => joined(changed),
            },
            Change::Replace(changed) => format!("{}; {}", joined(changed), effects.replace),
            Change::Undeclared => shown(self.held.iter().flat_map(|held| &held.fields)),
            Change::Failed(failure) => failure.message().to_owned(),
        }
    }

    /// Returns the question asked of this resource: whether to replace it, and whether to remove
    /// it when it is undeclared and not already archived.
    pub(crate) fn question(&self) -> Option<Question<'_>> {
        let archived = || {
            let held = self
                .held
                .as_ref()
                .and_then(|held| held.fields.get(ARCHIVED));
            self.resource.kind.archives() && held == Some(&Json::Bool(true))
        };
        match &self.change {
            Change::Replace(_) => Some(Question::Replace(self)),
            Change::Undeclared if !archived() => Some(Question::Remove(self)),
            Change::Unchanged
            | Change::Create
            | Change::Update(_)
            | Change::Undeclared
            | Change::Failed(_) => None,
        }
    }

    /// Returns the phase in which the pass makes the change: a removal in its step's deletion,
    /// any other change in its step.
    pub(crate) fn phase(&self) -> Phase {
        let step = self.resource.kind.step();
        match self.change {
            Change::Undeclared => Phase::Deletion(Reverse(step)),
            Change::Unchanged
            | Change::Create
            | Change::Update(_)
            | Change::Replace(_)
            | Change::Failed(_) => Phase::Step(step),
        }
    }
}

/// A question the plan asks before its pass, of one resource, named by it. Its `Display` is the
/// question: `delete <resource>`, `archive <resource>` or `replace <resource>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question<'a> {
    /// Whether to remove the entry's undeclared resource, as its kind removes it.
    Remove(&'a Entry),
    /// Whether to delete the entry's resource and create it again.
    Replace(&'a Entry),
}

impl Question<'_> {
    /// Returns the resource the question names.
    #[must_use]
    pub fn resource(&self) -> &Resource {
        match self {
            Question::Remove(entry) | Question::Replace(entry) => &entry.resource,
        }
    }

    /// Returns what agreeing does: a removal's effect, as `deletes the user with its mailbox and
    /// files`, or a replacement's differences and effect.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Question::Remove(entry) => entry.resource.kind.info().effects.remove.to_owned(),
            Question::Replace(entry) => entry.detail(),
        }
    }
}

impl fmt::Display for Question<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Question::Remove(entry) if entry.resource.kind.archives() => {
                write!(f, "archive {}", entry.resource)
            }
            Question::Remove(entry) => write!(f, "delete {}", entry.resource),
            Question::Replace(entry) => write!(f, "replace {}", entry.resource),
        }
    }
}

/// The plan: each resource declared, and each held of a kind the provider creates on request,
/// with its change, in the pass's order, removals last in reverse; and what could not be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    entries: Vec<Entry>,
    unread: Vec<(String, Failure)>,
}

impl Plan {
    /// Returns the plan of `declared` against `held`. A declared resource is matched to what its
    /// account holds at its name. A provider whose token failed is unread as one, and an account
    /// that could not be read as itself; neither plans a resource.
    #[must_use]
    pub fn new(declared: &BTreeMap<Resource, BTreeMap<String, Json>>, held: &Held) -> Plan {
        let mut unread = Vec::new();
        let mut read: BTreeMap<(Provider, &str), &[Listed]> = BTreeMap::new();
        for (provider, accounts) in held {
            match accounts {
                Err(failure) => unread.push((provider.to_string(), failure.clone())),
                Ok(accounts) => {
                    for (account, listed) in accounts {
                        match listed {
                            Ok(listed) => {
                                read.insert((*provider, account.as_str()), listed);
                            }
                            Err(failure) => {
                                unread.push((format!("{provider}/{account}"), failure.clone()));
                            }
                        }
                    }
                }
            }
        }
        let mut entries: Vec<Entry> = declared
            .iter()
            .filter_map(|(resource, fields)| {
                let key = (resource.kind.provider(), resource.account.as_str());
                let listed = read.get(&key)?;
                let held = listed
                    .iter()
                    .find(|listed| resource.kind.names(&listed.kind));
                Some(Entry {
                    resource: resource.clone(),
                    change: change(resource, fields, held),
                    declared: Some(fields.clone()),
                    held: held.cloned(),
                })
            })
            .collect();
        for ((provider, account), listed) in &read {
            let undeclared =
                listed
                    .iter()
                    .filter(|listed| listed.kind.creates())
                    .filter(|listed| {
                        !declared.keys().any(|resource| {
                            resource.kind.provider() == *provider
                                && resource.account == *account
                                && resource.kind.names(&listed.kind)
                        })
                    });
            entries.extend(undeclared.map(|listed| Entry {
                resource: Resource {
                    account: (*account).to_owned(),
                    kind: listed.kind.clone(),
                },
                change: Change::Undeclared,
                declared: None,
                held: Some(listed.clone()),
            }));
        }
        entries.sort_by_key(Entry::phase);
        Plan { entries, unread }
    }

    /// Returns each resource with its change, in the pass's order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Returns what could not be read: each provider whose token failed, by its name, and each
    /// account that failed its read, as `<provider>/<account>`, with why.
    #[must_use]
    pub fn unread(&self) -> &[(String, Failure)] {
        &self.unread
    }

    /// Returns each question the plan asks, in the pass's order.
    pub fn questions(&self) -> impl Iterator<Item = Question<'_>> {
        self.entries.iter().filter_map(Entry::question)
    }
}

impl<'a> IntoIterator for &'a Plan {
    type Item = &'a Entry;
    type IntoIter = slice::Iter<'a, Entry>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

/// Returns the change of the declared `resource` with `fields`, held as `held`.
fn change(resource: &Resource, fields: &Fields<Json>, held: Option<&Listed>) -> Change {
    let kind = &resource.kind;
    let Some(held) = held else {
        return if kind.creates() {
            Change::Create
        } else {
            Change::Failed(Failure::Refused(format!(
                "the provider holds no {}, and creates none on request",
                kind.name()
            )))
        };
    };
    let differences: Vec<Difference> = fields
        .iter()
        .filter(|(field, value)| !held.kind.agrees(field, held.fields.get(*field), value))
        .map(|(field, value)| Difference {
            field: field.clone(),
            held: held.fields.get(field).cloned().unwrap_or_default(),
            declared: value.clone(),
        })
        .collect();
    if differences.is_empty() {
        Change::Unchanged
    } else if differences
        .iter()
        .any(|difference| kind.info().replaces(&difference.field))
    {
        Change::Replace(differences)
    } else {
        Change::Update(differences)
    }
}
