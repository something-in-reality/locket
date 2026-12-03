//! [`Plan`]: the decision, made by one pure function from what is declared and what each account
//! holds, of each resource's [`Change`].

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde_json::Value as Json;

use crate::http::Failure;
use crate::kind::{Phase, Removal};
use crate::resource::{Kind, Provider, Resource};

/// A resource's fields by name: locket's spelling for a field it defines, and the provider's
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

/// What one read of an account lists: each resource of the kinds locket lists; each resource
/// whose own read failed, with why, while the rest of the account was read; what the provider
/// says of the account or of a resource of it; and the path of each member of the provider's
/// answers that locket's types do not read, as `result[].comment`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Each resource the account holds.
    pub listed: Vec<Listed>,
    /// Each resource whose read failed, by its kind, with why: the plan fails it.
    pub failed: Vec<(Kind, Failure)>,
    /// What the provider says of the account or of a resource of it.
    pub notes: BTreeSet<Note>,
    /// The paths of the members locket does not read.
    pub unseen: BTreeSet<String>,
    /// Each resource whose creation imports an image the machine running the pass gives
    /// ([`Images`](crate::Images)).
    pub imports: BTreeSet<Kind>,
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
    /// Returns the listing of `listed`, read whole, whose answers hold nothing locket does not
    /// read.
    fn from(listed: Vec<Listed>) -> Listing {
        Listing {
            listed,
            ..Listing::default()
        }
    }
}

impl Extend<Listing> for Listing {
    /// Adds each listing's resources, failures, notes, unread paths and imports.
    fn extend<I: IntoIterator<Item = Listing>>(&mut self, listings: I) {
        for listing in listings {
            self.listed.extend(listing.listed);
            self.failed.extend(listing.failed);
            self.notes.extend(listing.notes);
            self.unseen.extend(listing.unseen);
            self.imports.extend(listing.imports);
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

/// Returns `fields` as a line shows them: `<field>: <value>` of each that is not null, joined by
/// commas.
pub(crate) fn shown<'a>(fields: impl IntoIterator<Item = (&'a String, &'a Json)>) -> String {
    fields
        .into_iter()
        .filter(|(_, value)| !value.is_null())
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

/// What `deploy` does with one resource, with what doing it takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Declared and held, and every declared field agrees; or held, not declared and archived.
    Unchanged,
    /// Declared, and not held: it is created with these fields, its kind's defaults with the
    /// declared fields over them.
    Create(Fields<Json>),
    /// Declared and held as `held`, with fields that differ of those declared and its kind's
    /// defaults: they are set.
    Update {
        /// What the account holds.
        held: Listed,
        /// The declared fields whose held values differ.
        differences: Vec<Difference>,
    },
    /// Declared and held as `held`, with a differing field only a new object takes: it is
    /// deleted, then created with `fields`.
    Replace {
        /// What the account holds.
        held: Listed,
        /// The declared fields.
        fields: Fields<Json>,
        /// The declared fields whose held values differ.
        differences: Vec<Difference>,
    },
    /// Held, not declared, and of a kind the provider creates on request: removed as its kind
    /// removes it (deleted, archived, suspended).
    Remove(Listed),
    /// Declared with a value known once `awaits` exists, which a change of the same pass makes:
    /// created, or as `held` updated, with `fields` and that value. The pass makes it once the
    /// value is known.
    Pending {
        /// What the account holds at its name, when it holds one.
        held: Option<Listed>,
        /// The declared fields known.
        fields: Fields<Json>,
        /// The resource whose value it waits on.
        awaits: Resource,
    },
    /// Known to fail as planned: a declared kind that exists only with its parent and is not held,
    /// a resource whose read failed, or a name two held objects share, each then left alone. Its
    /// account makes no change of its kind.
    Failed(Failure),
}

/// Why a declared resource's value is not known: it waits on a resource not yet held, or the
/// read of what holds it failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unresolved {
    /// It is known once this resource exists.
    Awaits(Resource),
    /// It is unknown: the plan fails the resource with this.
    Failed(Failure),
}

/// What of a locket states a record, as the record's mark names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin<'a> {
    /// The locket's own modules.
    Locket,
    /// The host of this name.
    Host(&'a str),
}

impl fmt::Display for Origin<'_> {
    /// Writes `the locket`, or the host's name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Origin::Locket => f.write_str("the locket"),
            Origin::Host(host) => f.write_str(host),
        }
    }
}

/// One resource of the plan and its change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The resource.
    pub resource: Resource,
    /// What `deploy` does with it.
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
    /// Returns the word of the resource's line: `unchanged`, `new`, `changes`, `removed` or
    /// `failed`; a pending change's as what it makes.
    #[must_use]
    pub fn word(&self) -> &'static str {
        match self.change {
            Change::Unchanged => "unchanged",
            Change::Create(_) | Change::Pending { held: None, .. } => "new",
            Change::Update { .. } | Change::Replace { .. } | Change::Pending { .. } => "changes",
            Change::Remove(_) => "removed",
            Change::Failed(_) => "failed",
        }
    }

    /// Returns the detail of the resource's line: the fields it is created with, each field that
    /// differs as held and declared, or what a removed resource holds, with what the change does;
    /// or why it fails.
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
            Change::Remove(held) => {
                let held = shown(&held.fields);
                match self.effect() {
                    Some(effect) if held.is_empty() => effect.to_owned(),
                    Some(effect) => format!("{held}; {effect}"),
                    None => held,
                }
            }
            Change::Pending { awaits, .. } => format!("known once {awaits} exists"),
            Change::Failed(failure) => failure.message().to_owned(),
        }
    }

    /// Returns what of the locket states a record, as its mark names it, declared or held. A
    /// Google Cloud resource's key names its host itself.
    #[must_use]
    pub fn origin(&self) -> Option<Origin<'_>> {
        fn comment(fields: &Fields<Json>) -> Option<&str> {
            fields.get(crate::cloudflare::COMMENT)?.as_str()
        }
        let comment = match &self.change {
            Change::Create(fields)
            | Change::Replace { fields, .. }
            | Change::Pending { fields, .. } => comment(fields),
            Change::Update { held, differences } => differences
                .iter()
                .find(|difference| difference.field == crate::cloudflare::COMMENT)
                .and_then(|difference| difference.declared.as_str())
                .or_else(|| comment(&held.fields)),
            Change::Remove(held) => comment(&held.fields),
            Change::Unchanged | Change::Failed(_) => None,
        };
        let (_, host) = crate::mark::marked(comment?)?;
        Some(host.map_or(Origin::Locket, Origin::Host))
    }

    /// Returns what an update, a replacement or a removal does beyond setting its fields, as its
    /// kind states it: `verify`, `replace`, `archive`.
    #[must_use]
    pub fn effect(&self) -> Option<&'static str> {
        let effects = &self.resource.kind.info().effects;
        match self.change {
            Change::Update { .. } => effects.update,
            Change::Replace { .. } => Some(effects.replace),
            Change::Remove(_) => Some(effects.remove).filter(|effect| !effect.is_empty()),
            Change::Unchanged | Change::Create(_) | Change::Pending { .. } | Change::Failed(_) => {
                None
            }
        }
    }

    /// Returns how the pass removes the entry's resource: as its kind removes an object, which a
    /// provider creates on request, as any removed object's kind is.
    pub(crate) fn removal(&self) -> Removal {
        self.resource
            .kind
            .removal()
            .expect("a removed object's kind is created on request")
    }

    /// Returns the phase in which the pass makes the change: a removal in its step's deletion,
    /// any other change in its step.
    pub(crate) fn phase(&self) -> Phase {
        let step = self.resource.kind.step();
        match self.change {
            Change::Remove(_) => Phase::Deletion(Reverse(step)),
            Change::Unchanged
            | Change::Create(_)
            | Change::Update { .. }
            | Change::Replace { .. }
            | Change::Pending { .. }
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

/// The plan: each resource declared, each held of a kind the provider creates on request, and
/// each whose read failed, with its change, in the pass's order, removals last in reverse; what
/// could not be read; and its notes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    entries: Vec<Entry>,
    unread: Vec<(Subject, Failure)>,
    notes: Vec<(Subject, String)>,
    imports: BTreeSet<Kind>,
}

impl Plan {
    /// Returns the plan of `declared` against `held`. Each resource is keyed as [`identified`]
    /// keys it; a declared resource is matched to what its account holds at its name; a resource
    /// whose read failed is failed; a name two held objects share is failed, each object left
    /// alone; a held object no declaration names is removed, or unchanged where it is archived
    /// already. A provider whose token failed is unread as one, and an account that could not be
    /// read as itself; neither plans a resource.
    #[must_use]
    pub fn new(declared: &BTreeMap<Resource, BTreeMap<String, Json>>, held: &Held) -> Plan {
        Plan::of(declared, &BTreeMap::new(), held)
    }

    /// Returns the plan of `declared` and `unresolved` against `held`, as [`Plan::new`] plans,
    /// each resource of `unresolved`, keyed without its unknown value, with its known fields:
    /// pending on the resource it awaits, as held at its name, or failed.
    pub(crate) fn of(
        declared: &BTreeMap<Resource, Fields<Json>>,
        unresolved: &BTreeMap<Resource, (Fields<Json>, Unresolved)>,
        held: &Held,
    ) -> Plan {
        let mut declared = declared.clone();
        declared.extend(
            unresolved
                .iter()
                .map(|(resource, (fields, _))| (resource.clone(), fields.clone())),
        );
        let declared = &declared;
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
                        let (change, unanswered) = match unresolved.get(resource) {
                            Some((_, why)) => (pending(resource, fields, &held, why), Vec::new()),
                            None => change(resource, fields, &held),
                        };
                        uncompared.extend(unanswered.into_iter().map(|field| {
                            (
                                Subject::Resource(resource.clone()),
                                format!("{field} is not returned"),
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
                    [held] if archived(kind, held) => Change::Unchanged,
                    [held] => Change::Remove((*held).clone()),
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
                    format!("{provider} returns unread fields: {}", paths.join(", ")),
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
        let imports = read
            .values()
            .flat_map(|listing| listing.imports.iter().cloned())
            .collect();
        Plan {
            entries,
            unread,
            notes,
            imports,
        }
    }

    /// Returns each resource whose creation imports an image the machine running the pass gives.
    #[must_use]
    pub fn imports(&self) -> &BTreeSet<Kind> {
        &self.imports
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
    /// account or a resource; once per provider, the members its answers hold that locket does
    /// not read, a change of the provider's API seen before it fails a read; a creation that may
    /// be a rename of an undeclared resource; and each declared field a held resource's answer
    /// lacks, which is not compared.
    #[must_use]
    pub fn notes(&self) -> &[(Subject, String)] {
        &self.notes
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

/// Returns the note of each resource of `entries` created that may be a rename of one removed:
/// the first removed resource of its account and kind that holds each field the create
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
            Change::Remove(held)
                if other.resource.account == entry.resource.account
                    && other.resource.kind.step() == kind.step()
                    && differences(kind, &held.fields, &declared).is_empty() =>
            {
                Some((
                    Subject::Resource(entry.resource.clone()),
                    format!("may rename {}", other.resource),
                ))
            }
            _ => None,
        })
    })
}

/// Returns the change of the declared `resource`, whose value is not known for `why`, with its
/// known fields `declared`, held as `held`: pending on what it awaits, or failed.
fn pending(
    resource: &Resource,
    declared: &Fields<Json>,
    held: &[&Listed],
    why: &Unresolved,
) -> Change {
    let awaits = match why {
        Unresolved::Awaits(awaits) => awaits.clone(),
        Unresolved::Failed(failure) => return Change::Failed(failure.clone()),
    };
    let held = match held {
        [] => None,
        [held] => Some((*held).clone()),
        held => return Change::Failed(shared(held)),
    };
    let mut fields = resource.kind.own().defaults();
    fields.extend(declared.clone());
    Change::Pending {
        held,
        fields,
        awaits,
    }
}

/// Returns whether `held`, an object of `kind`, is archived, as its kind's removal archives it.
fn archived(kind: &Kind, held: &Listed) -> bool {
    kind.archived()
        .is_some_and(|field| held.fields.get(field) == Some(&Json::Bool(true)))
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
