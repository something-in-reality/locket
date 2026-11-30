//! [`plan`]: the decision, one pure function from what is declared, what the cluster owns and
//! what the providers hold to each resource's [`Change`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{EndpointId, Name};
use log::Offset;
use serde_json::Value as Json;

use crate::declaration::Declared;
use crate::record::{Kind, Provider, Provisions, Resource, State};
use crate::{cloudflare, github, google, resend};

/// A resource's fields by name: belmont's spelling for a field it defines, and the provider's
/// for the provider's own.
pub(crate) type Fields<V> = BTreeMap<String, V>;

/// One resource a provider holds, as one list of its kind returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its kind and name.
    pub kind: Kind,
    /// The provider's id of it, unique among the listed resources of its kind. `Listed`'s fields
    /// are public for `tests/plan.rs`, which states what a provider holds as a provider's listing
    /// answers it.
    pub id: String,
    /// The fields the declaration states, and those the provider assigns, as held.
    pub fields: Fields<Json>,
    /// Whether it bears the cluster's id.
    pub marked: bool,
}

/// What each account holds, by provider and account: every resource of the kinds belmont lists,
/// or why the account could not be read.
pub type Held = BTreeMap<(Provider, String), Result<Vec<Listed>, String>>;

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
    Failed(String),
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
                    format!("; {}", replace_effect(kind))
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
            Change::Update(changed) => match update_effect(kind) {
                Some(effect) => format!("{}; {effect}", joined(changed)),
                None => joined(changed),
            },
            Change::Replace(changed) if changed.is_empty() => {
                format!("--replace: {}", replace_effect(kind))
            }
            Change::Replace(changed) => {
                format!("{}; {}", joined(changed), replace_effect(kind))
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
            Change::Remove { .. } => remove_effect(kind).to_owned(),
            Change::Forget { .. } => String::from("already gone"),
            Change::Pending { offset, author } => format!(
                "the create begun at {offset} by {author} has no outcome, and the provider holds \
                 nothing at its name"
            ),
            Change::Failed(message) => message.clone(),
            Change::Unmanaged => {
                let fields = self.held.iter().flat_map(|held| &held.fields);
                fields
                    .map(|(field, value)| format!("{field}: {}", text(value)))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
    }

    /// Returns whether the plan removes this resource: deletes, archives or orphans it.
    #[must_use]
    pub fn is_removal(&self) -> bool {
        matches!(self.change, Change::Remove { .. })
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

    /// Returns what `apply` asks before this resource's change, per resource: `delete` or
    /// `archive` for a removal the provider can take, and `replace` for a replacement that
    /// `--replace` does not name. `None` when its change deletes nothing.
    #[must_use]
    pub fn asks(&self) -> Option<&'static str> {
        let kind = &self.resource.kind;
        let named = self
            .declared
            .as_ref()
            .is_some_and(|declared| declared.replace);
        match &self.change {
            Change::Remove { id: Some(_), .. } if kind.archives() => Some("archive"),
            Change::Remove { id: Some(_), .. } => Some("delete"),
            Change::Replace(_) if !named => Some("replace"),
            Change::Adopt { .. } if self.replaced() => Some("replace"),
            _ => None,
        }
    }

    /// Returns whether the plan asks before it adopts this resource.
    #[must_use]
    pub fn is_adoption(&self) -> bool {
        matches!(self.change, Change::Adopt { .. })
    }

    /// Returns the host whose machine this resource is.
    pub(crate) fn machine(&self) -> Option<&Name> {
        self.declared
            .as_ref()
            .filter(|_| self.resource.kind.boots())
            .and_then(|declared| declared.host.as_ref())
    }

    /// Returns the host whose machine the pass creates from an image: one new or replaced.
    #[must_use]
    pub fn image(&self) -> Option<&Name> {
        let creates = matches!(self.change, Change::Create { .. } | Change::Replace(_));
        self.machine().filter(|_| creates)
    }
}

/// Returns what an update of a resource of `kind` does beside setting its fields.
fn update_effect(kind: &Kind) -> Option<&'static str> {
    match kind {
        Kind::Google(google::Kind::Instance { .. }) => {
            Some("stops the instance, sets its machine type, and starts it")
        }
        Kind::Resend(resend::Kind::Domain { .. }) => Some("asks Resend to verify it"),
        _ => None,
    }
}

/// Returns what replacing a resource of `kind` does.
fn replace_effect(kind: &Kind) -> &'static str {
    match kind {
        Kind::Google(google::Kind::Instance { .. }) => {
            "deletes the instance and its disk, then creates it"
        }
        _ => "deletes it, then creates it",
    }
}

/// Returns what deleting a resource of `kind` does.
fn remove_effect(kind: &Kind) -> &'static str {
    match kind {
        Kind::Google(google::Kind::Instance { .. }) => "deletes the instance and its disk",
        Kind::Google(google::Kind::Address { .. }) => "releases the address",
        Kind::Github(github::Kind::Repository { .. }) => {
            "archives the repository, then ends the cluster's ownership of it"
        }
        _ => "deletes it",
    }
}

/// Returns whether a change of `field` of a resource of `kind` needs a new resource.
pub(crate) fn replaces(kind: &Kind, field: &str) -> bool {
    match kind {
        Kind::Google(kind) => google::replaces(kind, field),
        Kind::Github(kind) => github::replaces(kind, field),
        Kind::Resend(kind) => resend::replaces(kind, field),
        Kind::Cloudflare(_) => false,
    }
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
pub(crate) fn assigned(
    provisions: &Provisions,
    held: &Held,
    resource: &Resource,
    field: &str,
) -> Option<Json> {
    find(provisions, held, resource)?.fields.get(field).cloned()
}

/// Returns the plan: each resource `declared` names, `provisions` holds, or `held` holds with
/// the cluster's id or of a kind the provider creates, with its change; creations and changes in
/// the pass's order, then removals in reverse. A held resource of a kind the provider creates,
/// without the cluster's id, and neither declared nor owned, is [`Change::Unmanaged`].
///
/// An owned resource is matched to what is held by its id, and any other by its name.
#[must_use]
pub fn plan(
    declared: &BTreeMap<Resource, Declared>,
    provisions: &Provisions,
    held: &Held,
) -> Vec<Entry> {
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
    let unreachable: Vec<String> = entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.resource.kind,
                Kind::Cloudflare(cloudflare::Kind::DnsRecord { .. })
            ) && matches!(entry.change, Change::Remove { id: None, .. })
        })
        .map(|entry| entry.resource.to_string())
        .collect();
    if !unreachable.is_empty() {
        for entry in &mut entries {
            if matches!(
                entry.resource.kind,
                Kind::Google(google::Kind::Address { .. })
            ) && matches!(entry.change, Change::Remove { id: Some(_), .. })
            {
                entry.change = Change::Failed(format!(
                    "kept: {} may point at it, and its account is no longer declared to delete it",
                    unreachable.join(", ")
                ));
            }
        }
    }
    entries.sort_by_key(|entry| {
        let position = entry.resource.kind.step();
        let removal = matches!(entry.change, Change::Remove { .. } | Change::Forget { .. })
            || (entry.declared.is_none() && matches!(entry.change, Change::Failed(_)));
        (
            removal,
            if removal {
                usize::MAX - position
            } else {
                position
            },
        )
    });
    entries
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
        Some(Err(message)) => return Some((Change::Failed(message.clone()), None)),
        None if declared.is_none() && state.is_some() => {
            let change = Change::Remove {
                id: None,
                unnamed: false,
            };
            return Some((change, None));
        }
        None => {
            let change = Change::Failed(String::from("its account was not read"));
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
            Change::Failed(format!(
                "the provider holds no {}, and creates none on request",
                resource.kind.name()
            ))
        }
    };
    let removes = resource.kind.deletes() || resource.kind.archives();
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
            !matches!(value, Value::Known(value) if listed.fields.get(*field) == Some(value))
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
