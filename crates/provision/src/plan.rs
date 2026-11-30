//! [`Plan`]: the decision, made by one pure function from what is declared, what the cluster owns
//! and what the providers hold, of each resource's [`Change`], and the [`Question`]s it asks.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::slice;

use identity::{EndpointId, Name};
use log::Offset;
use serde::Serialize;
use serde_json::Value as Json;

use crate::declaration::Declared;
use crate::http::Failure;
use crate::kind::{Phase, Step};
use crate::record::{Kind, Provider, Provisions, Resource, State};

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

/// One resource a provider holds, as one list of its kind returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its kind and name.
    pub kind: Kind,
    /// The provider's id of it, unique among the listed resources of its kind.
    pub id: String,
    /// The fields the declaration states, and those the provider assigns, as held.
    pub fields: Fields<Json>,
    /// Whether it bears the cluster's id.
    pub marked: bool,
}

/// What each account holds, by provider and account: every resource of the kinds belmont lists,
/// or why the account could not be read.
pub type Held = BTreeMap<(Provider, String), Result<Vec<Listed>, Failure>>;

/// A declared field's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// Known as the plan is made.
    Known(Json),
    /// The field of another resource that its provider assigns, which the pass creates first:
    /// an address's IPv4 address, which an `A` record and an instance take.
    Assigned(Resource, &'static str),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Known(value) => f.pad(&text(value)),
            Value::Assigned(resource, field) => write!(f, "the {field} of {resource}"),
        }
    }
}

/// Returns `value` as a line shows it: a string as itself, any other value as JSON.
pub(crate) fn text(value: &Json) -> String {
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
    /// What the provider holds; null when it holds none.
    pub held: Json,
    /// What the declaration states.
    pub declared: Value,
}

impl fmt::Display for Difference {
    /// Writes `<field>: <held> -> <declared>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} -> {}",
            self.field,
            text(&self.held),
            self.declared
        )
    }
}

/// What `apply` does with one resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Owned, held by its id, and its declared fields are held.
    Unchanged,
    /// Pending, and held at its name with the cluster's id: the create is recorded as done.
    Confirm {
        /// The provider's id.
        id: String,
        /// The record that began the create.
        offset: Offset,
    },
    /// Declared, owned by nobody, and held at its name with the cluster's id: it is owned with
    /// no call to the provider.
    Import {
        /// The provider's id.
        id: String,
    },
    /// Declared, owned by nobody, and held at its name without the cluster's id: asked once, it
    /// is owned, marked where its kind holds the cluster's id, and its declared fields that
    /// differ are set.
    Adopt {
        /// The provider's id.
        id: String,
        /// The declared fields whose held values differ.
        differences: Vec<Difference>,
    },
    /// Declared, and held by nobody: it is created.
    Create {
        /// The id the cluster owned that the provider no longer holds.
        gone: Option<String>,
    },
    /// Owned and held, with declared fields that differ: they are set.
    Update(Vec<Difference>),
    /// Owned and held, with a declared field that only a new resource can take, or named by
    /// `--replace`: it is deleted, then created.
    Replace(Vec<Difference>),
    /// No longer declared: it is deleted, or archived for a repository, or orphaned, as its
    /// question answers.
    Remove {
        /// The provider's id; `None` when it can only be orphaned: its account is no longer
        /// declared, or its kind exists only with its parent.
        id: Option<String>,
        /// Whether it bears the cluster's id and the log names no owner.
        unnamed: bool,
    },
    /// Owned, no longer declared, and gone from the provider: the deletion is recorded.
    Forget {
        /// The id the cluster owned.
        id: String,
    },
    /// A create was begun and has no outcome, and the provider holds nothing at its name.
    Pending {
        /// The record that began it.
        offset: Offset,
        /// The endpoint that appended it.
        author: EndpointId,
    },
    /// Its account could not be read, or its kind exists only with its parent and the provider
    /// holds none: its step fails.
    Failed(Failure),
    /// Held without the cluster's id, and neither declared nor owned: it is printed and left
    /// alone.
    Unmanaged,
}

/// One resource of the plan and its change, with its declaration when it is declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The resource.
    pub resource: Resource,
    /// What `apply` does with it.
    pub change: Change,
    /// Its declaration.
    pub(crate) declared: Option<Declared>,
    /// What the provider holds of it.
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
    /// Returns the word of the resource's line: `unchanged`, `import`, `adopt`, `new`,
    /// `changes`, `removed`, `pending`, `failed` or `unmanaged`.
    #[must_use]
    pub fn word(&self) -> &'static str {
        match self.change {
            Change::Unchanged | Change::Confirm { .. } => "unchanged",
            Change::Import { .. } => "import",
            Change::Adopt { .. } => "adopt",
            Change::Create { .. } => "new",
            Change::Update(_) | Change::Replace(_) => "changes",
            Change::Remove { .. } | Change::Forget { .. } => "removed",
            Change::Pending { .. } => "pending",
            Change::Failed(_) => "failed",
            Change::Unmanaged => "unmanaged",
        }
    }

    /// Returns the detail of the resource's line.
    #[must_use]
    pub fn detail(&self) -> String {
        let fields = || {
            let fields = self.declared.iter().flat_map(|declared| &declared.fields);
            fields
                .map(|(field, value)| format!("{field}: {value}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let kind = &self.resource.kind;
        match &self.change {
            Change::Unchanged => String::new(),
            Change::Confirm { offset, .. } => format!("confirms the create begun at {offset}"),
            Change::Import { .. } => String::from("bears the cluster's id"),
            Change::Adopt { id, differences } if differences.is_empty() => {
                format!("{id} is held without the cluster's id")
            }
            Change::Adopt { id, differences } => {
                let replaced = differences
                    .iter()
                    .any(|difference| replaces(kind, &difference.field));
                let effect = if replaced {
                    format!("; {}", kind.info().effects.replace)
                } else {
                    String::new()
                };
                format!(
                    "{id} is held without the cluster's id; {}{effect}",
                    joined(differences)
                )
            }
            Change::Create { gone: None } => fields(),
            Change::Create { gone: Some(id) } => {
                format!("the provider no longer holds {id}; {}", fields())
            }
            Change::Update(changed) => match kind.info().effects.update {
                Some(effect) => format!("{}; {effect}", joined(changed)),
                None => joined(changed),
            },
            Change::Replace(changed) if changed.is_empty() => {
                format!("--replace: {}", kind.info().effects.replace)
            }
            Change::Replace(changed) => {
                format!("{}; {}", joined(changed), kind.info().effects.replace)
            }
            Change::Remove { id: None, .. } if !kind.creates() => {
                format!(
                    "the provider keeps a {}; it can only be orphaned",
                    kind.name()
                )
            }
            Change::Remove { id: None, .. } => {
                String::from("the account is no longer declared; it can only be orphaned")
            }
            Change::Remove { unnamed: true, .. } => {
                String::from("bears the cluster's id; the log names no owner")
            }
            Change::Remove { .. } => kind.info().effects.remove.to_owned(),
            Change::Forget { .. } => String::from("already gone"),
            Change::Pending { offset, author } => format!(
                "the create begun at {offset} by {author} has no outcome, and the provider holds \
                 nothing at its name"
            ),
            Change::Failed(failure) => failure.message().to_owned(),
            Change::Unmanaged => {
                let fields = self.held.iter().flat_map(|held| &held.fields);
                fields
                    .map(|(field, value)| format!("{field}: {}", text(value)))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
    }

    /// Returns whether an adoption's differences include a field only a new resource takes.
    pub(crate) fn replaced(&self) -> bool {
        match &self.change {
            Change::Adopt { differences, .. } => differences
                .iter()
                .any(|difference| replaces(&self.resource.kind, &difference.field)),
            _ => false,
        }
    }

    /// Returns the question asked of this resource alone: whether to remove a resource the
    /// provider can remove, and whether to replace one that `--replace` does not name.
    pub(crate) fn question(&self) -> Option<Question<'_>> {
        let named = self
            .declared
            .as_ref()
            .is_some_and(|declared| declared.replace);
        match &self.change {
            Change::Remove { id: Some(_), .. } => Some(Question::Remove(self)),
            Change::Replace(_) if !named => Some(Question::Replace(self)),
            Change::Adopt { .. } if self.replaced() => Some(Question::Replace(self)),
            Change::Unchanged
            | Change::Confirm { .. }
            | Change::Import { .. }
            | Change::Adopt { .. }
            | Change::Create { .. }
            | Change::Update(_)
            | Change::Replace(_)
            | Change::Remove { id: None, .. }
            | Change::Forget { .. }
            | Change::Pending { .. }
            | Change::Failed(_)
            | Change::Unmanaged => None,
        }
    }

    /// Returns the host whose machine this resource is.
    pub(crate) fn machine(&self) -> Option<&Name> {
        self.declared
            .as_ref()
            .filter(|_| self.resource.kind.boots())
            .and_then(|declared| declared.host.as_ref())
    }

    /// Returns the host whose machine the pass creates from an image: one new or replaced.
    fn image(&self) -> Option<&Name> {
        let creates = matches!(self.change, Change::Create { .. } | Change::Replace(_));
        self.machine().filter(|_| creates)
    }
}

/// Returns whether a change of `field` of a resource of `kind` needs a new resource.
pub(crate) fn replaces(kind: &Kind, field: &str) -> bool {
    kind.info().replaces(field)
}

/// Returns what `listed` holds of the owned `resource`: the resource of its kind whose id is
/// `id`.
fn by_id<'a>(listed: &'a [Listed], resource: &Resource, id: &str) -> Option<&'a Listed> {
    listed
        .iter()
        .find(|listed| listed.id == id && listed.kind.name() == resource.kind.name())
}

/// Returns what `held` holds of the declared `resource`, as its plan finds it: the listed
/// resource whose id the cluster owns, or else the one at its name, which the plan confirms,
/// imports or adopts.
fn find<'a>(provisions: &Provisions, held: &'a Held, resource: &Resource) -> Option<&'a Listed> {
    let key = (resource.kind.provider(), resource.account.clone());
    let listed = held.get(&key)?.as_ref().ok()?;
    match provisions.get(resource) {
        Some(State::Owned(id)) => by_id(listed, resource, id),
        _ => listed
            .iter()
            .find(|listed| resource.kind.names(&listed.kind)),
    }
}

/// Returns the value `held` holds of `field` of `resource`, as [`find`] finds it.
fn assigned(
    provisions: &Provisions,
    held: &Held,
    resource: &Resource,
    field: &str,
) -> Option<Json> {
    find(provisions, held, resource)?.fields.get(field).cloned()
}

/// A question the plan asks before its pass, whose answer is part of the pass's
/// [`Answers`](crate::Answers). Its `Display` is the question: `adopt 2 resources the providers
/// hold without the cluster's id`, `delete <resource>`, `archive <resource>`, `replace
/// <resource>`, `3 creates have no outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question<'a> {
    /// Whether to adopt the resources held at their names without the cluster's id: every
    /// [`Change::Adopt`] of the plan, as many as it holds.
    Adopt(usize),
    /// Whether to remove the entry's resource, as its kind removes it, or orphan it.
    Remove(&'a Entry),
    /// Whether to delete the entry's resource and create it again.
    Replace(&'a Entry),
    /// Whether to create again each declared resource of a [`Change::Pending`], or forget every
    /// pending create: as many as the plan holds.
    Settle(usize),
}

impl Question<'_> {
    /// Returns the resource a question of one resource names.
    #[must_use]
    pub fn resource(&self) -> Option<&Resource> {
        match self {
            Question::Remove(entry) | Question::Replace(entry) => Some(&entry.resource),
            Question::Adopt(_) | Question::Settle(_) => None,
        }
    }
}

impl fmt::Display for Question<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Question::Adopt(count) => write!(
                f,
                "adopt {count} resources the providers hold without the cluster's id"
            ),
            Question::Remove(entry) if entry.resource.kind.archives() => {
                write!(f, "archive {}", entry.resource)
            }
            Question::Remove(entry) => write!(f, "delete {}", entry.resource),
            Question::Replace(entry) => write!(f, "replace {}", entry.resource),
            Question::Settle(count) => write!(f, "{count} creates have no outcome"),
        }
    }
}

/// The plan: each resource `declared` names, `provisions` holds, or `held` holds with the
/// cluster's id or of a kind the provider creates, with its change; creations and changes in the
/// pass's order, then removals in reverse. A held resource of a kind the provider creates,
/// without the cluster's id, and neither declared nor owned, is [`Change::Unmanaged`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    entries: Vec<Entry>,
}

impl Plan {
    /// Returns the plan of `declared` against `provisions` and `held`. An owned resource is
    /// matched to what is held by its id, and any other by its name. A declared field another
    /// resource assigns is the value `held` holds of that resource, or stays
    /// [`Value::Assigned`] until the pass creates it.
    #[must_use]
    pub fn new(
        declared: &BTreeMap<Resource, Declared>,
        provisions: &Provisions,
        held: &Held,
    ) -> Plan {
        let declared: BTreeMap<Resource, Declared> = declared
            .iter()
            .map(|(resource, declared)| {
                let fields = declared
                    .fields
                    .iter()
                    .map(|(field, value)| {
                        let value = match value {
                            Value::Assigned(by, of) => assigned(provisions, held, by, of)
                                .map_or_else(|| value.clone(), Value::Known),
                            Value::Known(_) => value.clone(),
                        };
                        (field.clone(), value)
                    })
                    .collect();
                let declared = Declared {
                    fields,
                    ..declared.clone()
                };
                (resource.clone(), declared)
            })
            .collect();
        let owned: BTreeSet<&str> = provisions
            .iter()
            .filter_map(|(_, state)| match state {
                State::Owned(id) => Some(id.as_str()),
                State::Pending { .. } => None,
            })
            .collect();
        let mut resources: BTreeSet<Resource> = declared.keys().cloned().collect();
        resources.extend(provisions.iter().map(|(resource, _)| resource.clone()));
        for ((_, account), listed) in held {
            let seen = listed
                .iter()
                .flatten()
                .filter(|listed| listed.marked || listed.kind.creates());
            resources.extend(
                seen.filter(|listed| !owned.contains(listed.id.as_str()))
                    .filter(|listed| {
                        !declared.keys().any(|resource| {
                            resource.account == *account && resource.kind.names(&listed.kind)
                        })
                    })
                    .map(|listed| Resource {
                        account: account.clone(),
                        kind: listed.kind.clone(),
                    }),
            );
        }
        let mut entries: Vec<Entry> = resources
            .into_iter()
            .filter_map(|resource| {
                let declaration = declared.get(&resource);
                let (change, listed) = change(&resource, declaration, provisions, held)?;
                Some(Entry {
                    resource,
                    change,
                    declared: declaration.cloned(),
                    held: listed.cloned(),
                })
            })
            .collect();
        let orphaned: Vec<(Step, String)> = entries
            .iter()
            .filter(|entry| matches!(entry.change, Change::Remove { id: None, .. }))
            .map(|entry| (entry.resource.kind.step(), entry.resource.to_string()))
            .collect();
        for entry in &mut entries {
            let pointing: Vec<&str> = orphaned
                .iter()
                .filter(|(step, _)| entry.resource.kind.info().pointed_at_by.contains(step))
                .map(|(_, resource)| resource.as_str())
                .collect();
            if !pointing.is_empty() && matches!(entry.change, Change::Remove { id: Some(_), .. }) {
                entry.change = Change::Failed(Failure::Refused(format!(
                    "kept: {} may point at it, and its account is no longer declared to delete it",
                    pointing.join(", ")
                )));
            }
        }
        entries.sort_by_key(|entry| {
            let step = entry.resource.kind.step();
            let removal = matches!(entry.change, Change::Remove { .. } | Change::Forget { .. })
                || (entry.declared.is_none() && matches!(entry.change, Change::Failed(_)));
            if removal {
                Phase::Deletion(Reverse(step))
            } else {
                Phase::Step(step)
            }
        });
        Plan { entries }
    }

    /// Returns each resource with its change, in the pass's order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Returns each question the plan asks, in order: whether to adopt, each removal and
    /// replacement, and how to settle the pending creates.
    pub fn questions(&self) -> impl Iterator<Item = Question<'_>> {
        let count = |of: fn(&Change) -> bool| {
            let count = self
                .entries
                .iter()
                .filter(|entry| of(&entry.change))
                .count();
            (count > 0).then_some(count)
        };
        let adopt = count(|change| matches!(change, Change::Adopt { .. }));
        let settle = count(|change| matches!(change, Change::Pending { .. }));
        let adopt = adopt.map(Question::Adopt);
        let settle = settle.map(Question::Settle);
        adopt
            .into_iter()
            .chain(self.entries.iter().filter_map(Entry::question))
            .chain(settle)
    }

    /// Returns each host whose machine the pass creates from its image: one new or replaced.
    pub fn images(&self) -> impl Iterator<Item = &Name> {
        self.entries.iter().filter_map(Entry::image)
    }
}

impl<'a> IntoIterator for &'a Plan {
    type Item = &'a Entry;
    type IntoIter = slice::Iter<'a, Entry>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

/// Returns `resource`'s change with what the provider holds of it, or `None` when it is neither
/// declared nor owned and is left alone.
fn change<'a>(
    resource: &Resource,
    declared: Option<&Declared>,
    provisions: &Provisions,
    held: &'a Held,
) -> Option<(Change, Option<&'a Listed>)> {
    let state = provisions.get(resource);
    let key = (resource.kind.provider(), resource.account.clone());
    let listed = match held.get(&key) {
        Some(Ok(listed)) => listed,
        Some(Err(failure)) => return Some((Change::Failed(failure.clone()), None)),
        None if declared.is_none() && state.is_some() => {
            let change = Change::Remove {
                id: None,
                unnamed: false,
            };
            return Some((change, None));
        }
        None => {
            let change = Change::Failed(Failure::Refused(String::from("its account was not read")));
            return Some((change, None));
        }
    };
    let at_name = listed
        .iter()
        .find(|listed| resource.kind.names(&listed.kind));
    let by_id = match state {
        Some(State::Owned(id)) => by_id(listed, resource, id),
        _ => None,
    };
    let adopt = |declared: &Declared, listed: &Listed| Change::Adopt {
        id: listed.id.clone(),
        differences: differences(declared, listed),
    };
    let create = |gone: Option<String>| {
        if resource.kind.creates() {
            Change::Create { gone }
        } else {
            Change::Failed(Failure::Refused(format!(
                "the provider holds no {}, and creates none on request",
                resource.kind.name()
            )))
        }
    };
    let removes = resource.kind.creates();
    let remove = |id: &str, unnamed: bool| Change::Remove {
        id: removes.then(|| id.to_owned()),
        unnamed,
    };
    let change = match (declared, state) {
        (Some(declared), Some(State::Owned(id))) => match by_id {
            Some(listed) => compare(resource, declared, listed),
            None => match at_name {
                Some(listed) if listed.marked => Change::Import {
                    id: listed.id.clone(),
                },
                Some(listed) => adopt(declared, listed),
                None => create(Some(id.clone())),
            },
        },
        (Some(declared), Some(State::Pending { offset, author })) => match at_name {
            Some(listed) if listed.marked => Change::Confirm {
                id: listed.id.clone(),
                offset: *offset,
            },
            Some(listed) => adopt(declared, listed),
            None => Change::Pending {
                offset: *offset,
                author: *author,
            },
        },
        (Some(declared), None) => match at_name {
            Some(listed) if listed.marked => Change::Import {
                id: listed.id.clone(),
            },
            Some(listed) => adopt(declared, listed),
            None => create(None),
        },
        (None, Some(State::Owned(id))) => match by_id {
            Some(listed) => remove(&listed.id, false),
            None => Change::Forget { id: id.clone() },
        },
        (None, Some(State::Pending { offset, author })) => Change::Pending {
            offset: *offset,
            author: *author,
        },
        (None, None) => match at_name? {
            listed if listed.marked => remove(&listed.id, true),
            listed if listed.kind.creates() => Change::Unmanaged,
            _ => return None,
        },
    };
    Some((change, by_id.or(at_name)))
}

/// Returns the declared fields of `declared` whose values `listed` does not hold.
fn differences(declared: &Declared, listed: &Listed) -> Vec<Difference> {
    declared
        .fields
        .iter()
        .filter(|(field, value)| {
            !matches!(value, Value::Known(value)
                if listed.kind.agrees(field, listed.fields.get(*field), value))
        })
        .map(|(field, value)| Difference {
            field: field.clone(),
            held: listed.fields.get(field).cloned().unwrap_or_default(),
            declared: value.clone(),
        })
        .collect()
}

/// Returns the change of an owned `resource`, held as `listed`, against its declaration.
fn compare(resource: &Resource, declared: &Declared, listed: &Listed) -> Change {
    let differences = differences(declared, listed);
    let replaced = differences
        .iter()
        .any(|difference| replaces(&resource.kind, &difference.field));
    if declared.replace || replaced {
        Change::Replace(differences)
    } else if differences.is_empty() {
        Change::Unchanged
    } else {
        Change::Update(differences)
    }
}
