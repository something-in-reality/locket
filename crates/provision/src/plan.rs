//! [`Plan`]: the decision, made by one pure function from what is declared and what each account
//! holds, of each resource's [`Change`], and the [`Question`]s it asks.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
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

/// What one read of an account lists: each resource of the kinds belmont lists, and the path of
/// each member of the provider's answers that belmont's types do not read, as
/// `result[].comment`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Each resource the account holds.
    pub listed: Vec<Listed>,
    /// The paths of the members belmont does not read.
    pub unseen: BTreeSet<String>,
}

impl From<Vec<Listed>> for Listing {
    /// Returns the listing of `listed`, whose answers hold nothing belmont does not read.
    fn from(listed: Vec<Listed>) -> Listing {
        Listing {
            listed,
            unseen: BTreeSet::new(),
        }
    }
}

impl Extend<Listing> for Listing {
    /// Adds each listing's resources and unread paths.
    fn extend<I: IntoIterator<Item = Listing>>(&mut self, listings: I) {
        for listing in listings {
            self.listed.extend(listing.listed);
            self.unseen.extend(listing.unseen);
        }
    }
}

/// What each provider's accounts hold, by provider: why its token failed, or by account its
/// listing, or why the account could not be read.
pub type Held = BTreeMap<Provider, Result<BTreeMap<String, Result<Listing, Failure>>, Failure>>;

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

/// What `apply` does with one resource, with what doing it takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Declared and held, and every declared field agrees.
    Unchanged,
    /// Declared, and not held: it is created with these fields, its kind's defaults with the
    /// declared fields over them.
    Create(Fields<Json>),
    /// Declared and held as `held`, with fields that differ of those declared and its kind's
    /// defaults: they are set, a field whose change destroys or discloses something only once
    /// agreed to.
    Update {
        /// What the account holds.
        held: Listed,
        /// The declared fields whose held values differ.
        differences: Vec<Difference>,
    },
    /// Declared and held as `held`, with a differing field only a new object takes: once agreed
    /// to, it is deleted, then created with `fields`.
    Replace {
        /// What the account holds.
        held: Listed,
        /// The declared fields.
        fields: Fields<Json>,
        /// The declared fields whose held values differ.
        differences: Vec<Difference>,
    },
    /// Held, not declared, and of a kind the provider creates on request: left alone, or deleted
    /// (archived for a repository) once agreed to.
    Undeclared(Listed),
    /// Known to fail as planned: a declared kind that exists only with its parent and is not held,
    /// or a name two held objects share, each then left alone. Its account makes no change of its
    /// kind.
    Failed(Failure),
}

/// One resource of the plan and its change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The resource.
    pub resource: Resource,
    /// What `apply` does with it.
    pub change: Change,
}

/// Returns `differences` as a line shows them, joined by commas.
pub(crate) fn joined<'a>(differences: impl IntoIterator<Item = &'a Difference>) -> String {
    differences
        .into_iter()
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
            Change::Create(_) => "new",
            Change::Update { .. } | Change::Replace { .. } => "changes",
            Change::Undeclared(_) => "undeclared",
            Change::Failed(_) => "failed",
        }
    }

    /// Returns the detail of the resource's line: the fields it is created with, each field that
    /// differs as held and declared with what the change does, or what an undeclared resource
    /// holds.
    #[must_use]
    pub fn detail(&self) -> String {
        let effects = &self.resource.kind.info().effects;
        match &self.change {
            Change::Unchanged => String::new(),
            Change::Create(fields) => shown(fields),
            Change::Update { differences, .. } => match effects.update {
                Some(effect) => format!("{}; {effect}", joined(differences)),
                None => joined(differences),
            },
            Change::Replace { differences, .. } => {
                format!("{}; {}", joined(differences), effects.replace)
            }
            Change::Undeclared(held) => shown(&held.fields),
            Change::Failed(failure) => failure.message().to_owned(),
        }
    }

    /// Returns the differences of an update whose change destroys or discloses something, which
    /// are made only once agreed to.
    pub(crate) fn asked(&self) -> impl Iterator<Item = &Difference> {
        let info = self.resource.kind.info();
        let differences = match &self.change {
            Change::Update { differences, .. } => differences.as_slice(),
            _ => &[],
        };
        differences
            .iter()
            .filter(move |difference| info.asks(&difference.field))
    }

    /// Returns the question asked of this resource: whether to replace it, whether to make an
    /// update whose change destroys or discloses something, and whether to remove it when it is
    /// undeclared and not already archived.
    pub(crate) fn question(&self) -> Option<Question<'_>> {
        match &self.change {
            Change::Replace { .. } => Some(Question::Replace(self)),
            Change::Update { .. } if self.asked().next().is_some() => Some(Question::Update(self)),
            Change::Undeclared(held)
                if !(self.resource.kind.archives()
                    && held.fields.get(ARCHIVED) == Some(&Json::Bool(true))) =>
            {
                Some(Question::Remove(self))
            }
            Change::Unchanged
            | Change::Create(_)
            | Change::Update { .. }
            | Change::Undeclared(_)
            | Change::Failed(_) => None,
        }
    }

    /// Returns the phase in which the pass makes the change: a removal in its step's deletion,
    /// any other change in its step.
    pub(crate) fn phase(&self) -> Phase {
        let step = self.resource.kind.step();
        match self.change {
            Change::Undeclared(_) => Phase::Deletion(Reverse(step)),
            Change::Unchanged
            | Change::Create(_)
            | Change::Update { .. }
            | Change::Replace { .. }
            | Change::Failed(_) => Phase::Step(step),
        }
    }
}

/// A question the plan asks before its pass, of one resource, named by it. Its `Display` is the
/// question: `delete <resource>`, `archive <resource>`, `change <resource>` or `replace
/// <resource>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question<'a> {
    /// Whether to remove the entry's undeclared resource, as its kind removes it.
    Remove(&'a Entry),
    /// Whether to set the entry's fields whose change destroys or discloses something.
    Update(&'a Entry),
    /// Whether to delete the entry's resource and create it again.
    Replace(&'a Entry),
}

impl Question<'_> {
    /// Returns the resource the question names.
    #[must_use]
    pub fn resource(&self) -> &Resource {
        match self {
            Question::Remove(entry) | Question::Update(entry) | Question::Replace(entry) => {
                &entry.resource
            }
        }
    }

    /// Returns what agreeing does: a removal's effect, as `deletes the user with its mailbox and
    /// files`, the fields an update sets as held and declared, or a replacement's differences
    /// and effect.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Question::Remove(entry) => entry.resource.kind.info().effects.remove.to_owned(),
            Question::Update(entry) => joined(entry.asked()),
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
            Question::Update(entry) => write!(f, "change {}", entry.resource),
            Question::Replace(entry) => write!(f, "replace {}", entry.resource),
        }
    }
}

/// The plan: each resource declared, and each held of a kind the provider creates on request,
/// with its change, in the pass's order, removals last in reverse; what could not be read; and
/// what each account's answers hold that belmont does not read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    entries: Vec<Entry>,
    unread: Vec<(String, Failure)>,
    unseen: Vec<(String, BTreeSet<String>)>,
}

impl Plan {
    /// Returns the plan of `declared` against `held`. A declared resource is matched to what its
    /// account holds at its name; a name two held objects share is failed, each object left
    /// alone. A provider whose token failed is unread as one, and an account that could not be
    /// read as itself; neither plans a resource.
    #[must_use]
    pub fn new(declared: &BTreeMap<Resource, BTreeMap<String, Json>>, held: &Held) -> Plan {
        let mut unread = Vec::new();
        let mut unseen = Vec::new();
        let mut read: BTreeMap<(Provider, &str), &[Listed]> = BTreeMap::new();
        for (provider, accounts) in held {
            match accounts {
                Err(failure) => unread.push((provider.to_string(), failure.clone())),
                Ok(accounts) => {
                    for (account, listed) in accounts {
                        match listed {
                            Ok(listing) => {
                                read.insert((*provider, account.as_str()), &listing.listed);
                                if !listing.unseen.is_empty() {
                                    let subject = format!("{provider}/{account}");
                                    unseen.push((subject, listing.unseen.clone()));
                                }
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
                let held: Vec<&Listed> = read
                    .get(&key)?
                    .iter()
                    .filter(|listed| resource.kind.names(&listed.kind))
                    .collect();
                Some(Entry {
                    resource: resource.clone(),
                    change: change(resource, fields, &held),
                })
            })
            .collect();
        for ((provider, account), listed) in &read {
            let mut undeclared: BTreeMap<&Kind, Vec<&Listed>> = BTreeMap::new();
            for listed in listed.iter().filter(|listed| listed.kind.creates()) {
                let named = declared.keys().any(|resource| {
                    resource.kind.provider() == *provider
                        && resource.account == *account
                        && resource.kind.names(&listed.kind)
                });
                if !named {
                    undeclared.entry(&listed.kind).or_default().push(listed);
                }
            }
            entries.extend(undeclared.into_iter().map(|(kind, held)| {
                let change = match held.as_slice() {
                    [held] => Change::Undeclared((*held).clone()),
                    held => Change::Failed(shared(held)),
                };
                Entry {
                    resource: Resource {
                        account: (*account).to_owned(),
                        kind: kind.clone(),
                    },
                    change,
                }
            }));
        }
        entries.sort_by_key(Entry::phase);
        Plan {
            entries,
            unread,
            unseen,
        }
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

    /// Returns each account whose provider's answers hold members belmont does not read, as
    /// `<provider>/<account>`, with their paths: a change of the provider's API, seen before it
    /// fails a read.
    #[must_use]
    pub fn unseen(&self) -> &[(String, BTreeSet<String>)] {
        &self.unseen
    }

    /// Returns each question the plan asks, in the pass's order.
    pub fn questions(&self) -> impl Iterator<Item = Question<'_>> {
        self.entries.iter().filter_map(Entry::question)
    }

    /// Returns the entry of `resource`, when the plan holds one.
    pub(crate) fn entry(&self, resource: &Resource) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.resource == *resource)
    }

    /// Returns each resource created that may be a rename of an undeclared one: the first
    /// undeclared resource of its account and kind that holds each field the create declares
    /// beyond its kind's defaults, when it declares one.
    pub fn renames(&self) -> impl Iterator<Item = (&Resource, &Resource)> {
        self.entries.iter().filter_map(|entry| {
            let Change::Create(fields) = &entry.change else {
                return None;
            };
            let kind = &entry.resource.kind;
            let defaults = kind.defaults();
            let declared: Fields<Json> = fields
                .iter()
                .filter(|(field, _)| !defaults.contains_key(*field))
                .map(|(field, value)| (field.clone(), value.clone()))
                .collect();
            if declared.is_empty() {
                return None;
            }
            self.entries.iter().find_map(|other| match &other.change {
                Change::Undeclared(held)
                    if other.resource.account == entry.resource.account
                        && other.resource.kind.step() == kind.step()
                        && differences(kind, &held.fields, &declared).is_empty() =>
                {
                    Some((&entry.resource, &other.resource))
                }
                _ => None,
            })
        })
    }
}

impl<'a> IntoIterator for &'a Plan {
    type Item = &'a Entry;
    type IntoIter = slice::Iter<'a, Entry>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

/// Returns the failure of a name `held`, two or more objects, share: each is left alone.
fn shared(held: &[&Listed]) -> Failure {
    let ids: Vec<&str> = held.iter().map(|held| held.id.as_str()).collect();
    Failure::Refused(format!(
        "{} objects share this name, held as {}; each is left alone",
        ids.len(),
        ids.join(", ")
    ))
}

/// Returns the fields of `declared` whose values in `held`, an object of `kind`, do not agree, as
/// the kind compares them.
pub(crate) fn differences(
    kind: &Kind,
    held: &Fields<Json>,
    declared: &Fields<Json>,
) -> Vec<Difference> {
    declared
        .iter()
        .filter(|(field, value)| !kind.agrees(field, held.get(*field), value))
        .map(|(field, value)| Difference {
            field: field.clone(),
            held: held.get(field).cloned().unwrap_or_default(),
            declared: value.clone(),
        })
        .collect()
}

/// Returns the change of the declared `resource` with `declared`, held as `held`: what its
/// account lists at its name. Its kind's defaults are declared where `declared` leaves them out.
fn change(resource: &Resource, declared: &Fields<Json>, held: &[&Listed]) -> Change {
    let kind = &resource.kind;
    let mut fields = kind.defaults();
    fields.extend(declared.clone());
    let held = match held {
        [] if kind.creates() => return Change::Create(fields),
        [] => {
            return Change::Failed(Failure::Refused(format!(
                "the provider holds no {}, and creates none on request",
                kind.name()
            )));
        }
        [held] => *held,
        held => return Change::Failed(shared(held)),
    };
    let differences = differences(kind, &held.fields, &fields);
    let held = held.clone();
    if differences.is_empty() {
        Change::Unchanged
    } else if differences
        .iter()
        .any(|difference| kind.info().replaces(&difference.field))
    {
        Change::Replace {
            held,
            fields,
            differences,
        }
    } else {
        Change::Update { held, differences }
    }
}
