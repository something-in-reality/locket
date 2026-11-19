//! [`plan`]: the decision, one pure function from what is declared, what the cluster owns and
//! what the providers hold to each resource's [`Change`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{EndpointId, Name};
use log::Offset;

use crate::declaration::Declared;
use crate::record::{Kind, Provider, Provisions, Resource, State};
use crate::{cloudflare, google};

/// A resource's fields by name, as belmont's grammar spells them.
pub(crate) type Fields<V> = BTreeMap<&'static str, V>;

/// One resource a provider holds, as one list of its kind returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its kind and name.
    pub kind: Kind,
    /// The provider's id of it. `Listed`'s fields are public for `tests/plan.rs`, which states
    /// what a provider holds as a provider's listing answers it.
    pub id: String,
    /// The fields the declaration states, and those the provider assigns, as held.
    pub fields: Fields<String>,
    /// Whether it bears the cluster's id.
    pub marked: bool,
}

/// What each account holds, by provider and account: every resource of the kinds belmont lists,
/// or why the account could not be read.
pub type Held = BTreeMap<(Provider, Name), Result<Vec<Listed>, String>>;

/// A declared field's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// Known as the plan is made.
    Known(String),
    /// Assigned by the provider to another resource, which the pass creates first: an `A`
    /// record's address.
    Assigned(Resource),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Known(value) => f.pad(value),
            Value::Assigned(resource) => write!(f, "the address of {resource}"),
        }
    }
}

/// A declared field whose held value differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// The field.
    pub field: &'static str,
    /// What the provider holds.
    pub held: String,
    /// What the declaration states.
    pub declared: Value,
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
    /// No longer declared: it is deleted or orphaned, as the question answers.
    Remove {
        /// The provider's id; `None` when its account is no longer declared, so it can only be
        /// orphaned.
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
    /// Held at a declared name without the cluster's id: `apply` ends before anything is
    /// appended.
    Conflict(String),
    /// Its account could not be read: its step fails.
    Failed(String),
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

impl Entry {
    /// Returns the word of the resource's line: `unchanged`, `import`, `new`, `changes`,
    /// `removed`, `pending`, `conflict` or `failed`.
    #[must_use]
    pub fn word(&self) -> &'static str {
        match self.change {
            Change::Unchanged | Change::Confirm { .. } => "unchanged",
            Change::Import { .. } => "import",
            Change::Create { .. } => "new",
            Change::Update(_) | Change::Replace(_) => "changes",
            Change::Remove { .. } | Change::Forget { .. } => "removed",
            Change::Pending { .. } => "pending",
            Change::Conflict(_) => "conflict",
            Change::Failed(_) => "failed",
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
        let differences = |differences: &[Difference]| {
            differences
                .iter()
                .map(|difference| {
                    format!(
                        "{}: {} -> {}",
                        difference.field, difference.held, difference.declared
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        match &self.change {
            Change::Unchanged => String::new(),
            Change::Confirm { offset, .. } => format!("confirms the create begun at {offset}"),
            Change::Import { .. } => String::from("bears the cluster's id"),
            Change::Create { gone: None } => fields(),
            Change::Create { gone: Some(id) } => {
                format!("the provider no longer holds {id}; {}", fields())
            }
            Change::Update(changed) => match update_effect(&self.resource.kind) {
                Some(effect) => format!("{}; {effect}", differences(changed)),
                None => differences(changed),
            },
            Change::Replace(changed) if changed.is_empty() => {
                String::from("--replace: deletes the instance and its disk, then creates it")
            }
            Change::Replace(changed) => format!(
                "{}; deletes the instance and its disk, then creates it",
                differences(changed)
            ),
            Change::Remove { id: None, .. } => {
                String::from("the account is no longer declared; it can only be orphaned")
            }
            Change::Remove { unnamed: true, .. } => {
                String::from("bears the cluster's id; the log names no owner")
            }
            Change::Remove { .. } => remove_effect(&self.resource.kind).to_owned(),
            Change::Forget { .. } if matches!(self.resource.kind, Kind::Cloudflare(_)) => {
                String::from("not listed; read by its id, and deleted if it stands")
            }
            Change::Forget { .. } => String::from("already gone"),
            Change::Pending { offset, author } => format!(
                "the create begun at {offset} by {author} has no outcome, and the provider holds \
                 nothing at its name"
            ),
            Change::Conflict(message) | Change::Failed(message) => message.clone(),
        }
    }

    /// Returns whether the plan asks before it removes this resource.
    #[must_use]
    pub fn is_removal(&self) -> bool {
        matches!(self.change, Change::Remove { .. })
    }

    /// Returns the host whose instance the pass creates from an image: one new or replaced.
    #[must_use]
    pub fn image(&self) -> Option<&Name> {
        let creates = matches!(self.change, Change::Create { .. } | Change::Replace(_));
        let instance = matches!(
            self.resource.kind,
            Kind::Google(google::Kind::Instance { .. })
        );
        self.declared
            .as_ref()
            .filter(|_| creates && instance)
            .map(|declared| &declared.host)
    }
}

/// Returns what an update of a resource of `kind` does beside setting its fields.
fn update_effect(kind: &Kind) -> Option<&'static str> {
    match kind {
        Kind::Google(google::Kind::Instance { .. }) => {
            Some("stops the instance, sets its machine type, and starts it")
        }
        Kind::Google(_) | Kind::Cloudflare(_) => None,
    }
}

/// Returns what deleting a resource of `kind` does.
fn remove_effect(kind: &Kind) -> &'static str {
    match kind {
        Kind::Google(google::Kind::Instance { .. }) => "deletes the instance and its disk",
        Kind::Google(google::Kind::Address { .. }) => "releases the address",
        Kind::Google(google::Kind::Firewall { .. }) | Kind::Cloudflare(_) => "deletes it",
    }
}

/// Returns whether a change of `field` of a resource of `kind` needs a new resource.
fn replaces(kind: &Kind, field: &str) -> bool {
    match kind {
        Kind::Google(kind) => google::replaces(kind, field),
        Kind::Cloudflare(_) => false,
    }
}

/// Returns the position of `kind`'s step in the pass's order.
pub(crate) fn step(kind: &Kind) -> u8 {
    match kind {
        Kind::Google(google::Kind::Address { .. }) => 0,
        Kind::Google(google::Kind::Instance { .. }) => 1,
        Kind::Google(google::Kind::Firewall { .. }) => 2,
        Kind::Cloudflare(cloudflare::Kind::DnsRecord { .. }) => 3,
    }
}

/// Returns what `held` holds of `resource`: the listed resource whose id the cluster owns, or
/// else the one at its name that bears the cluster's id.
fn find<'a>(provisions: &Provisions, held: &'a Held, resource: &Resource) -> Option<&'a Listed> {
    let key = (resource.kind.provider(), resource.account.clone());
    let listed = held.get(&key)?.as_ref().ok()?;
    match provisions.get(resource) {
        Some(State::Owned(id)) => listed.iter().find(|listed| listed.id == *id),
        _ => listed
            .iter()
            .find(|listed| listed.kind == resource.kind && listed.marked),
    }
}

/// Returns the value `held` holds of `field` of `resource`, as [`find`] finds it.
pub(crate) fn assigned(
    provisions: &Provisions,
    held: &Held,
    resource: &Resource,
    field: &str,
) -> Option<String> {
    find(provisions, held, resource)?.fields.get(field).cloned()
}

/// Returns the plan: each resource `declared` names, `provisions` holds, or `held` holds with
/// the cluster's id, with its change; creations and changes in the pass's order, then removals
/// in reverse.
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
        let marked = listed.iter().flatten().filter(|listed| listed.marked);
        resources.extend(
            marked
                .filter(|listed| !owned.contains(listed.id.as_str()))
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
            matches!(entry.resource.kind, Kind::Cloudflare(_))
                && matches!(entry.change, Change::Remove { id: None, .. })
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
        let position = step(&entry.resource.kind);
        let removal = matches!(entry.change, Change::Remove { .. } | Change::Forget { .. })
            || (entry.declared.is_none() && matches!(entry.change, Change::Failed(_)));
        (
            removal,
            if removal {
                u8::MAX - position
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
    let at_name = listed.iter().find(|listed| listed.kind == resource.kind);
    let by_id = match state {
        Some(State::Owned(id)) => listed.iter().find(|listed| listed.id == *id),
        _ => None,
    };
    let unmarked = |listed: &Listed| {
        Change::Conflict(format!(
            "the provider holds {} at its name without the cluster's id",
            listed.id
        ))
    };
    let change = match (declared, state) {
        (Some(declared), Some(State::Owned(id))) => match by_id {
            Some(listed) => compare(resource, declared, listed),
            None => match at_name {
                Some(listed) if listed.marked => Change::Import {
                    id: listed.id.clone(),
                },
                Some(listed) => unmarked(listed),
                None => Change::Create {
                    gone: Some(id.clone()),
                },
            },
        },
        (Some(_), Some(State::Pending { offset, author })) => match at_name {
            Some(listed) if listed.marked => Change::Confirm {
                id: listed.id.clone(),
                offset: *offset,
            },
            Some(listed) => Change::Conflict(format!(
                "the create begun at {offset} by {author} has no outcome, and the provider holds \
                 {} at its name without the cluster's id",
                listed.id
            )),
            None => Change::Pending {
                offset: *offset,
                author: *author,
            },
        },
        (Some(_), None) => match at_name {
            Some(listed) if listed.marked => Change::Import {
                id: listed.id.clone(),
            },
            Some(listed) => unmarked(listed),
            None => Change::Create { gone: None },
        },
        (None, Some(State::Owned(id))) => match by_id {
            Some(listed) => Change::Remove {
                id: Some(listed.id.clone()),
                unnamed: false,
            },
            None => Change::Forget { id: id.clone() },
        },
        (None, Some(State::Pending { offset, author })) => Change::Pending {
            offset: *offset,
            author: *author,
        },
        (None, None) => Change::Remove {
            id: Some(at_name.filter(|listed| listed.marked)?.id.clone()),
            unnamed: true,
        },
    };
    Some((change, by_id.or(at_name)))
}

/// Returns the change of an owned `resource`, held as `listed`, against its declaration.
fn compare(resource: &Resource, declared: &Declared, listed: &Listed) -> Change {
    let differences: Vec<Difference> = declared
        .fields
        .iter()
        .filter(|(field, value)| {
            !matches!(value, Value::Known(value) if listed.fields.get(*field) == Some(value))
        })
        .map(|(field, value)| Difference {
            field,
            held: listed.fields.get(field).cloned().unwrap_or_default(),
            declared: value.clone(),
        })
        .collect();
    let replaced = differences
        .iter()
        .any(|difference| replaces(&resource.kind, difference.field));
    if declared.replace || replaced {
        Change::Replace(differences)
    } else if differences.is_empty() {
        Change::Unchanged
    } else {
        Change::Update(differences)
    }
}
