//! [`Plan`]: the decision, made by one pure function from what is declared and what each account
//! holds, of each resource's [`Change`], and the [`Question`]s it asks.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde_json::Value as Json;

use crate::http::Failure;
use crate::kind::{Phase, Removal};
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

/// What one read of an account lists: each resource of the kinds belmont lists; each resource
/// whose own read failed, with why, while the rest of the account was read; what the provider
/// says of the account or of a resource of it; and the path of each member of the provider's
/// answers that belmont's types do not read, as `result[].comment`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Each resource the account holds.
    pub listed: Vec<Listed>,
    /// Each resource whose read failed, by its kind, with why: the plan fails it.
    pub failed: Vec<(Kind, Failure)>,
    /// What the provider says of the account or of a resource of it.
    pub notes: BTreeSet<Note>,
    /// The paths of the members belmont does not read.
    pub unseen: BTreeSet<String>,
}

/// What a provider says of an account it read, or of one resource of it, which the plan prints
/// and which changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Note {
    /// The resource's kind; `None` for the account.
    pub kind: Option<Kind>,
    /// What the provider says.
    pub text: String,
}

impl From<Vec<Listed>> for Listing {
    /// Returns the listing of `listed`, read whole, whose answers hold nothing belmont does not
    /// read.
    fn from(listed: Vec<Listed>) -> Listing {
        Listing {
            listed,
            ..Listing::default()
        }
    }
}

impl Extend<Listing> for Listing {
    /// Adds each listing's resources, failures, notes and unread paths.
    fn extend<I: IntoIterator<Item = Listing>>(&mut self, listings: I) {
        for listing in listings {
            self.listed.extend(listing.listed);
            self.failed.extend(listing.failed);
            self.notes.extend(listing.notes);
            self.unseen.extend(listing.unseen);
        }
    }
}

/// What each provider's accounts hold, by provider: why its token failed, or by account its
/// listing, or why the account could not be read.
pub type Held = BTreeMap<Provider, Result<BTreeMap<String, Result<Listing, Failure>>, Failure>>;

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
    /// Held, not declared, and of a kind the provider creates on request: left alone, or removed
    /// as its kind removes it (deleted, archived, suspended) once agreed to.
    Undeclared(Listed),
    /// Known to fail as planned: a declared kind that exists only with its parent and is not held,
    /// a resource whose read failed, or a name two held objects share, each then left alone. Its
    /// account makes no change of its kind.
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
        match &self.change {
            Change::Unchanged => String::new(),
            Change::Create(fields) => shown(fields),
            Change::Update { differences, .. } | Change::Replace { differences, .. } => {
                match self.effect() {
                    Some(effect) => format!("{}; {effect}", joined(differences)),
                    None => joined(differences),
                }
            }
            Change::Undeclared(held) => shown(&held.fields),
            Change::Failed(failure) => failure.message().to_owned(),
        }
    }

    /// Returns what an update or a replacement does beyond setting its fields, as its kind states
    /// it: `asks Resend to verify it`, `deletes it, then creates it`.
    #[must_use]
    pub fn effect(&self) -> Option<&'static str> {
        let effects = &self.resource.kind.info().effects;
        match self.change {
            Change::Update { .. } => effects.update,
            Change::Replace { .. } => Some(effects.replace),
            Change::Unchanged | Change::Create(_) | Change::Undeclared(_) | Change::Failed(_) => {
                None
            }
        }
    }

    /// Returns the differences of an update or a create whose change destroys, discloses or
    /// grants something, which are made only once agreed to: of an update, each its kind asks;
    /// of a create, each field it ranks above the lowest value.
    pub(crate) fn asked(&self) -> Vec<Difference> {
        let info = self.resource.kind.info();
        match &self.change {
            Change::Update { differences, .. } => differences
                .iter()
                .filter(|difference| info.asks(difference))
                .cloned()
                .collect(),
            Change::Create(fields) => fields
                .iter()
                .map(|(field, value)| Difference {
                    field: field.clone(),
                    held: Json::Null,
                    declared: value.clone(),
                })
                .filter(|difference| info.rises(difference))
                .collect(),
            Change::Unchanged
            | Change::Replace { .. }
            | Change::Undeclared(_)
            | Change::Failed(_) => Vec::new(),
        }
    }

    /// Returns the question asked of this resource: whether to replace it, whether to make an
    /// update or a create whose change destroys, discloses or grants something, and whether to
    /// remove it when it is undeclared and not already archived.
    pub(crate) fn question(&self) -> Option<Question<'_>> {
        let kind = &self.resource.kind;
        match &self.change {
            Change::Replace { .. } => Some(Question::Replace(self)),
            Change::Update { .. } if !self.asked().is_empty() => Some(Question::Update(self)),
            Change::Create(_) if !self.asked().is_empty() => Some(Question::Create(self)),
            Change::Undeclared(held)
                if !kind
                    .archived()
                    .is_some_and(|field| held.fields.get(field) == Some(&Json::Bool(true))) =>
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

    /// Returns how the pass removes the entry's undeclared resource: as its kind removes an
    /// object, which a provider creates on request, as any undeclared object's kind is.
    pub(crate) fn removal(&self) -> Removal {
        self.resource
            .kind
            .removal()
            .expect("an undeclared object's kind is created on request")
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

/// What a plan's note or failed read is of: a provider, one of its accounts, or a resource.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Subject {
    /// A provider.
    Provider(Provider),
    /// An account of a provider, by its name.
    Account(Provider, String),
    /// A resource.
    Resource(Resource),
}

impl fmt::Display for Subject {
    /// Writes `<provider>`, `<provider>/<account>` or the resource.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Subject::Provider(provider) => write!(f, "{provider}"),
            Subject::Account(provider, account) => write!(f, "{provider}/{account}"),
            Subject::Resource(resource) => write!(f, "{resource}"),
        }
    }
}

/// A question the plan asks before its pass, of one resource, named by it. Its `Display` is the
/// question: its kind's removal (`delete <resource>`, `archive <resource>`, `suspend
/// <resource>`), `create <resource>`, `change <resource>` or `replace <resource>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question<'a> {
    /// Whether to remove the entry's undeclared resource, as its kind removes it.
    Remove(&'a Entry),
    /// Whether to create the entry's resource with fields that grant something.
    Create(&'a Entry),
    /// Whether to set the entry's fields whose change destroys, discloses or grants something.
    Update(&'a Entry),
    /// Whether to delete the entry's resource and create it again.
    Replace(&'a Entry),
}

impl Question<'_> {
    /// Returns the resource the question names.
    #[must_use]
    pub fn resource(&self) -> &Resource {
        match self {
            Question::Remove(entry)
            | Question::Create(entry)
            | Question::Update(entry)
            | Question::Replace(entry) => &entry.resource,
        }
    }

    /// Returns what agreeing does: a removal's effect, as `deletes the user with its mailbox and
    /// files`, the asked fields a create or an update sets as held and declared, or a
    /// replacement's differences and effect.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Question::Remove(entry) => entry.resource.kind.info().effects.remove.to_owned(),
            Question::Create(entry) | Question::Update(entry) => joined(&entry.asked()),
            Question::Replace(entry) => entry.detail(),
        }
    }
}

impl Question<'_> {
    /// Returns the question's verb: the removal's verb of the resource's kind (`delete`,
    /// `archive`, `suspend`), `create`, `change` or `replace`.
    #[must_use]
    pub fn verb(&self) -> &'static str {
        match self {
            Question::Remove(entry) => entry.removal().verb(),
            Question::Create(_) => "create",
            Question::Update(_) => "change",
            Question::Replace(_) => "replace",
        }
    }
}

impl fmt::Display for Question<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.verb(), self.resource())
    }
}

/// The plan: each resource declared, each held of a kind the provider creates on request, and
/// each whose read failed, with its change, in the pass's order, removals last in reverse; what
/// could not be read; and its notes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    entries: Vec<Entry>,
    unread: Vec<(Subject, Failure)>,
    notes: Vec<(Subject, String)>,
}

impl Plan {
    /// Returns the plan of `declared` against `held`. Each resource is keyed as [`identified`]
    /// keys it; a declared resource is matched to what its account holds at its name; a resource
    /// whose read failed is failed; a name two held objects share is failed, each object left
    /// alone. A provider whose token failed is unread as one, and an account that could not be
    /// read as itself; neither plans a resource.
    #[must_use]
    pub fn new(declared: &BTreeMap<Resource, BTreeMap<String, Json>>, held: &Held) -> Plan {
        let mut unread = Vec::new();
        let mut read: BTreeMap<Account<'_>, &Listing> = BTreeMap::new();
        for (provider, accounts) in held {
            match accounts {
                Err(failure) => unread.push((Subject::Provider(*provider), failure.clone())),
                Ok(accounts) => {
                    for (account, listing) in accounts {
                        match listing {
                            Ok(listing) => {
                                read.insert((*provider, account.as_str()), listing);
                            }
                            Err(failure) => {
                                let account = Subject::Account(*provider, account.clone());
                                unread.push((account, failure.clone()));
                            }
                        }
                    }
                }
            }
        }
        let (declared, read) = identified(declared, &read);
        let mut uncompared: Vec<(Subject, String)> = Vec::new();
        let mut entries: Vec<Entry> = declared
            .iter()
            .filter_map(|(resource, fields)| {
                let listing = read.get(&(resource.kind.provider(), resource.account.as_str()))?;
                let failed = listing
                    .failed
                    .iter()
                    .find(|(kind, _)| resource.kind.names(kind));
                let change = match failed {
                    Some((_, failure)) => Change::Failed(failure.clone()),
                    None => {
                        let held: Vec<&Listed> = listing
                            .listed
                            .iter()
                            .filter(|listed| resource.kind.names(&listed.kind))
                            .collect();
                        let (change, unanswered) = change(resource, fields, &held);
                        uncompared.extend(unanswered.into_iter().map(|field| {
                            (
                                Subject::Resource(resource.clone()),
                                format!("{field} is not returned, so it is not compared"),
                            )
                        }));
                        change
                    }
                };
                Some(Entry {
                    resource: resource.clone(),
                    change,
                })
            })
            .collect();
        for ((provider, account), listing) in &read {
            let resource = |kind: &Kind| Resource {
                account: (*account).to_owned(),
                kind: kind.clone(),
            };
            let declares = |kind: &Kind| {
                declared.keys().any(|resource| {
                    resource.kind.provider() == *provider
                        && resource.account == *account
                        && resource.kind.names(kind)
                })
            };
            entries.extend(
                listing
                    .failed
                    .iter()
                    .filter(|(kind, _)| !declares(kind))
                    .map(|(kind, failure)| Entry {
                        resource: resource(kind),
                        change: Change::Failed(failure.clone()),
                    }),
            );
            let mut undeclared: BTreeMap<&Kind, Vec<&Listed>> = BTreeMap::new();
            for listed in listing.listed.iter().filter(|listed| {
                listed.kind.creates()
                    && !declares(&listed.kind)
                    && !listing
                        .failed
                        .iter()
                        .any(|(kind, _)| kind.names(&listed.kind))
            }) {
                undeclared.entry(&listed.kind).or_default().push(listed);
            }
            entries.extend(undeclared.into_iter().map(|(kind, held)| {
                let change = match held.as_slice() {
                    [held] => Change::Undeclared((*held).clone()),
                    held => Change::Failed(shared(held)),
                };
                Entry {
                    resource: resource(kind),
                    change,
                }
            }));
        }
        entries.sort_by_key(Entry::phase);
        let mut unseen: BTreeMap<Provider, BTreeSet<&str>> = BTreeMap::new();
        for ((provider, _), listing) in &read {
            let paths = listing.unseen.iter().map(String::as_str);
            unseen.entry(*provider).or_default().extend(paths);
        }
        let unseen = unseen
            .into_iter()
            .filter(|(_, paths)| !paths.is_empty())
            .map(|(provider, paths)| {
                let paths: Vec<&str> = paths.into_iter().collect();
                (
                    Subject::Provider(provider),
                    format!(
                        "{provider} returns fields belmont does not read: {}",
                        paths.join(", ")
                    ),
                )
            });
        let mut notes: Vec<(Subject, String)> = read
            .iter()
            .flat_map(|((provider, account), listing)| notes(*provider, account, listing))
            .chain(unseen)
            .chain(renames(&entries))
            .chain(uncompared)
            .collect();
        notes.sort_by_cached_key(|(subject, text)| (subject.to_string(), text.clone()));
        Plan {
            entries,
            unread,
            notes,
        }
    }

    /// Returns each resource with its change, in the pass's order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Returns what could not be read: each provider whose token failed, and each account that
    /// failed its read, with why.
    #[must_use]
    pub fn unread(&self) -> &[(Subject, Failure)] {
        &self.unread
    }

    /// Returns the plan's notes, each of a provider, of an account or of a resource, with its
    /// text, in the order of their subjects as written: what a provider says of an
    /// account or a resource; once per provider, the members its answers hold that belmont does
    /// not read, a change of the provider's API seen before it fails a read; a creation that may
    /// be a rename of an undeclared resource; and each declared field a held resource's answer
    /// lacks, which is not compared.
    #[must_use]
    pub fn notes(&self) -> &[(Subject, String)] {
        &self.notes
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

    /// Returns whether the plan read `resource`'s account: its provider's token opened, and the
    /// account's read did not fail.
    pub(crate) fn reads(&self, resource: &Resource) -> bool {
        let provider = resource.kind.provider();
        !self.unread.iter().any(|(subject, _)| match subject {
            Subject::Provider(unread) => *unread == provider,
            Subject::Account(unread, account) => {
                *unread == provider && *account == resource.account
            }
            Subject::Resource(_) => false,
        })
    }
}

/// An account: its provider and its name.
type Account<'a> = (Provider, &'a str);

/// Returns `declared` and each listing of `read` keyed as their account identifies its objects: an
/// object whose key without its discriminator ([`Kind::discriminator`]) its account declares at
/// most once and holds at most once is keyed by that key, and holds its discriminator as a field;
/// any other object keeps its key.
fn identified<'a>(
    declared: &BTreeMap<Resource, Fields<Json>>,
    read: &BTreeMap<Account<'a>, &Listing>,
) -> (
    BTreeMap<Resource, Fields<Json>>,
    BTreeMap<Account<'a>, Listing>,
) {
    let widened = |account: &str, kind: &Kind| {
        let (kind, field, value) = kind.discriminator()?;
        let account = account.to_owned();
        Some((Resource { account, kind }, field, value))
    };
    let mut counts: BTreeMap<Resource, (usize, usize)> = BTreeMap::new();
    for resource in declared.keys() {
        if let Some((key, ..)) = widened(&resource.account, &resource.kind) {
            counts.entry(key).or_default().0 += 1;
        }
    }
    for ((_, account), listing) in read {
        for listed in &listing.listed {
            if let Some((key, ..)) = widened(account, &listed.kind) {
                counts.entry(key).or_default().1 += 1;
            }
        }
    }
    let identify = |account: &str, kind: &mut Kind, fields: &mut Fields<Json>| {
        if let Some((key, field, value)) = widened(account, kind)
            && matches!(counts.get(&key), Some((0..=1, 0..=1)))
        {
            *kind = key.kind;
            fields.insert(field, value);
        }
    };
    let declared = declared
        .iter()
        .map(|(resource, fields)| {
            let (mut resource, mut fields) = (resource.clone(), fields.clone());
            identify(&resource.account, &mut resource.kind, &mut fields);
            (resource, fields)
        })
        .collect();
    let read = read
        .iter()
        .map(|(account, listing)| {
            let mut listing = (*listing).clone();
            for listed in &mut listing.listed {
                identify(account.1, &mut listed.kind, &mut listed.fields);
            }
            (*account, listing)
        })
        .collect();
    (declared, read)
}

/// Returns the notes of `account` of `provider`, read as `listing`: what the provider says of the
/// account or of a resource of it.
fn notes(provider: Provider, account: &str, listing: &Listing) -> Vec<(Subject, String)> {
    let subject = |kind: &Option<Kind>| match kind {
        Some(kind) => Subject::Resource(Resource {
            account: account.to_owned(),
            kind: kind.clone(),
        }),
        None => Subject::Account(provider, account.to_owned()),
    };
    listing
        .notes
        .iter()
        .map(|note| (subject(&note.kind), note.text.clone()))
        .collect()
}

/// Returns the note of each resource of `entries` created that may be a rename of an undeclared
/// one: the first undeclared resource of its account and kind that holds each field the create
/// declares beyond its kind's defaults, when it declares one.
fn renames(entries: &[Entry]) -> impl Iterator<Item = (Subject, String)> {
    entries.iter().filter_map(|entry| {
        let Change::Create(fields) = &entry.change else {
            return None;
        };
        let kind = &entry.resource.kind;
        let defaults = kind.own().defaults();
        let declared: Fields<Json> = fields
            .iter()
            .filter(|(field, _)| !defaults.contains_key(*field))
            .map(|(field, value)| (field.clone(), value.clone()))
            .collect();
        if declared.is_empty() {
            return None;
        }
        entries.iter().find_map(|other| match &other.change {
            Change::Undeclared(held)
                if other.resource.account == entry.resource.account
                    && other.resource.kind.step() == kind.step()
                    && differences(kind, &held.fields, &declared).is_empty() =>
            {
                Some((
                    Subject::Resource(entry.resource.clone()),
                    format!(
                        "may be a rename of {}, which holds its fields",
                        other.resource
                    ),
                ))
            }
            _ => None,
        })
    })
}

/// Returns the failure of a name `held`, two or more objects, share.
fn shared(held: &[&Listed]) -> Failure {
    let ids: Vec<&str> = held.iter().map(|held| held.id.as_str()).collect();
    Failure::Refused(format!("duplicate name: held as {}", ids.join(", ")))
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
        .filter(|(field, value)| !kind.own().agrees(field, held.get(*field), value))
        .map(|(field, value)| Difference {
            field: field.clone(),
            held: held.get(field).cloned().unwrap_or_default(),
            declared: value.clone(),
        })
        .collect()
}

/// Returns the change of the declared `resource` with `declared`, held as `held`: what its
/// account lists at its name. Its kind's defaults are declared where `declared` leaves them out.
/// Of a held resource, the plan compares the fields its kind compares, and those of them its
/// provider's answer holds; it returns the others, which are neither compared nor sent.
fn change(resource: &Resource, declared: &Fields<Json>, held: &[&Listed]) -> (Change, Vec<String>) {
    let kind = &resource.kind;
    let mut fields = kind.own().defaults();
    fields.extend(declared.clone());
    let held = match held {
        [] if kind.creates() => return (Change::Create(fields), Vec::new()),
        [] => {
            let failure = Failure::Refused(format!("{} not found", kind.name()));
            return (Change::Failed(failure), Vec::new());
        }
        [held] => *held,
        held => return (Change::Failed(shared(held)), Vec::new()),
    };
    let (answered, unanswered): (Fields<Json>, Fields<Json>) = kind
        .own()
        .compared(&held.fields, &fields)
        .into_iter()
        .partition(|(field, _)| held.fields.contains_key(field));
    let unanswered = unanswered.into_keys().collect();
    let differences = differences(kind, &held.fields, &answered);
    let held = held.clone();
    let change = if differences.is_empty() {
        Change::Unchanged
    } else if differences
        .iter()
        .any(|difference| kind.own().replaces(difference))
    {
        Change::Replace {
            held,
            fields,
            differences,
        }
    } else {
        Change::Update { held, differences }
    };
    (change, unanswered)
}
