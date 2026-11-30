//! [`Accounts`]: the declared accounts with their tokens opened, which read what each account
//! holds and make the plan's changes in one pass.
//!
//! The pass first records what needs no call: confirmations, imports, deletions already done at
//! the provider, and orphanings. Then it runs one step for each kind of [`ORDER`] in order,
//! creating, adopting, updating and replacing, then one for each kind in reverse, deleting:
//! addresses, instances, firewall rules, Cloudflare's, GitHub's and Resend's kinds, then their
//! deletions back to the firewall rules' and the addresses'. A host's machine is deleted in its
//! own step, before its successor is created. So a record stands only over an address that
//! stands, and one host's seed runs on one machine. Each call appends its `Provision`, is made
//! through the account's [`DynProvider`], and appends the outcome. The first change that fails
//! stops the pass.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::{LocalBoxFuture, join_all};
use identity::{Format as _, Name, Root, Sealed, Seed};
use log::Offset;
use secrecy::SecretString;
use serde_json::Value as Json;

use crate::declaration::{Declaration, File};
use crate::error::{Error, Result};
use crate::plan::{Change, Difference, Entry, Fields, Held, Value, text};
use crate::provider::{Context, Done, DynProvider, Journal, Made};
use crate::record::{Action, Kind, ORDER, Outcome, Provider, Provision, Provisions, Resource};
use crate::{cloudflare, github, google, resend};

/// How long an account has to answer its listing.
const READ: Duration = Duration::from_secs(60);

/// The declared accounts, each with its token opened, or why it could not be.
#[derive(Debug)]
pub struct Accounts {
    clients: BTreeMap<(Provider, String), Result<Box<dyn DynProvider>, String>>,
}

/// The answers a person gave to the plan's questions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answers {
    /// Each resource whose question, [`Entry::asks`], was agreed to: a removal deleted, or
    /// archived for a repository, and a replacement deleted and created again. Any other removal
    /// is orphaned, and any other replacement fails its step.
    pub agreed: BTreeSet<Resource>,
    /// The pending creates' question's.
    pub settle: Settle,
}

/// The answer to the question a pending create asks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Settle {
    /// Create each declared resource again.
    #[default]
    Create,
    /// End each pending create, which the next plan decides afresh.
    Forget,
}

/// What the pass reports as it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A resource's line: its word, `created`, `updated`, `deleted`, `archived`, `orphaned`,
    /// `imported`, `adopted`, `confirmed`, `forgotten` or `failed`, and its detail.
    Line(Resource, &'static str, String),
    /// What the pass does between lines.
    Note(String),
}

/// What a pass did: the hosts whose machine it created or restarted, the step it stopped at with
/// the steps that did not run, and the staging it left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Passed {
    /// The hosts whose machine the pass created.
    pub created: BTreeSet<Name>,
    /// Where the pass stopped, and the steps that did not run.
    pub stopped: Option<String>,
    /// The hosts whose machine the pass updated, which restarts it to set its machine type.
    pub restarted: BTreeSet<Name>,
    /// Each staging resource or file the pass failed to delete, with why.
    pub left: Vec<String>,
}

impl Declaration {
    /// Opens each account's client with its provider's token, opened under `root`. An account
    /// whose provider's token is missing, fails to open or fails to read as its provider's
    /// credential is held with why, and its step fails.
    #[must_use]
    pub fn open(&self, root: &Seed<Root>) -> Accounts {
        let clients = self
            .accounts
            .iter()
            .map(|(key, file)| {
                let (provider, _) = key;
                let opened = || -> Result<Box<dyn DynProvider>> {
                    let path = self.token(*provider);
                    let sealed = self.tokens.get(provider).ok_or_else(|| {
                        Error::declared(format!(
                            "expected the token {path}, found none; seal it with `belmont secret \
                             {path}`"
                        ))
                    })?;
                    let sealed = Sealed::decode(sealed).map_err(|source| Error::Sealed {
                        path: path.clone(),
                        source,
                    })?;
                    let plaintext =
                        root.open(&[path.as_bytes()], &sealed)
                            .map_err(|source| Error::Sealed {
                                path: path.clone(),
                                source,
                            })?;
                    let text = std::str::from_utf8(&plaintext).map_err(|_| Error::Token {
                        path: path.clone(),
                        message: String::from("expected text, found other bytes"),
                    })?;
                    let mark = self.mark.clone();
                    let bearer = || SecretString::from(text.trim().to_owned());
                    Ok(match file {
                        File::Google(file) => {
                            Box::new(google::Client::new(file, text, mark).map_err(|message| {
                                Error::Token {
                                    path: path.clone(),
                                    message,
                                }
                            })?)
                        }
                        File::Cloudflare(file) => {
                            Box::new(cloudflare::Client::new(file, bearer(), mark))
                        }
                        File::Github(file) => Box::new(github::Client::new(file, bearer())),
                        File::Resend(file) => Box::new(resend::Client::new(file, bearer())),
                    })
                };
                (key.clone(), opened().map_err(|error| error.to_string()))
            })
            .collect();
        Accounts { clients }
    }
}

impl Accounts {
    /// Returns each account whose provider's token is missing or fails to open, with why.
    pub fn unopened(&self) -> impl Iterator<Item = (Provider, &str, &str)> {
        self.clients
            .iter()
            .filter_map(|((provider, account), client)| {
                client
                    .as_ref()
                    .err()
                    .map(|why| (*provider, account.as_str(), why.as_str()))
            })
    }

    /// Lists what each account holds, the accounts at once, each within its bound: the kinds it
    /// declares and those `provisions` holds of it, so a resource the cluster owns and the
    /// listing lacks is gone.
    pub async fn read(&self, provisions: &Provisions) -> Held {
        let reads = self.clients.iter().map(|(key, client)| async move {
            let (provider, account) = key;
            let owned: Vec<&Kind> = provisions
                .iter()
                .map(|(resource, _)| resource)
                .filter(|resource| {
                    resource.account == *account && resource.kind.provider() == *provider
                })
                .map(|resource| &resource.kind)
                .collect();
            let read = async {
                let listed = match client {
                    Err(message) => return Err(message.clone()),
                    Ok(client) => client.read(&owned).await,
                };
                listed.map_err(|failure| failure.message().to_owned())
            };
            let read = tokio::time::timeout(READ, read)
                .await
                .unwrap_or_else(|_| Err(format!("did not answer within {} s", READ.as_secs())));
            (key.clone(), read)
        });
        join_all(reads).await.into_iter().collect()
    }

    /// Deletes the staging a run left in each account: a Google project's images and buckets
    /// that bear the cluster's label. Returns a note of each deletion, and of each account that
    /// could not be swept.
    pub async fn sweep(&self) -> Vec<String> {
        let mut notes = Vec::new();
        for ((provider, account), client) in &self.clients {
            let Ok(client) = client else {
                continue;
            };
            match tokio::time::timeout(READ, client.sweep()).await {
                Ok(Ok(deleted)) => notes.extend(deleted.into_iter().map(|deleted| {
                    format!("deleted {deleted} that a run left in {provider}/{account}")
                })),
                Ok(Err(failure)) => notes.push(format!(
                    "the staging a run left in {provider}/{account} was not deleted: {}",
                    failure.message()
                )),
                Err(_) => notes.push(format!(
                    "the staging a run left in {provider}/{account} was not deleted: no answer \
                     within {} s",
                    READ.as_secs()
                )),
            }
        }
        notes
    }

    /// Returns the client of `resource`'s account, or why it has none.
    fn client(&self, resource: &Resource) -> Result<&dyn DynProvider, String> {
        let key = (resource.kind.provider(), resource.account.clone());
        match self.clients.get(&key) {
            Some(Ok(client)) => Ok(client.as_ref()),
            Some(Err(message)) => Err(message.clone()),
            None => Err(String::from("its account is no longer declared")),
        }
    }

    /// Returns the last `lines` lines of the first serial port of `host`'s machine, as
    /// `declaration` declares it.
    ///
    /// # Errors
    ///
    /// The provider's refusal, or why it did not answer, when the output cannot be read.
    pub async fn serial_output(
        &self,
        declaration: &Declaration,
        host: &Name,
        lines: usize,
    ) -> Result<String, String> {
        let declared = declaration
            .declared(&Provisions::default(), &Held::new(), &BTreeSet::new())
            .map_err(|error| error.to_string())?;
        let (resource, declared) = declared
            .iter()
            .find(|(resource, declared)| {
                resource.kind.boots() && declared.host.as_ref() == Some(host)
            })
            .ok_or_else(|| format!("host `{host}` declares no instance"))?;
        let fields: Fields<Json> = declared
            .fields
            .iter()
            .filter_map(|(field, value)| match value {
                Value::Known(value) => Some((field.clone(), value.clone())),
                Value::Assigned(..) => None,
            })
            .collect();
        let output = self
            .client(resource)?
            .serial_output(&resource.kind, &fields)
            .await
            .map_err(|failure| failure.message().to_owned())?;
        let all: Vec<&str> = output.lines().collect();
        Ok(all[all.len().saturating_sub(lines)..].join("\n"))
    }

    /// Makes the changes of `plan` with `answers` to its questions and its pending creates. A
    /// host's machine is created from the stamped disk `images` holds for its host. Each change
    /// appends through `append`, which appends conditionally on the topic's newest record, and
    /// `report` hears each line and note.
    ///
    /// # Errors
    ///
    /// What `append` returns when an append fails; the pass stops there.
    pub async fn pass(
        &self,
        plan: &[Entry],
        answers: Answers,
        images: &BTreeMap<Name, PathBuf>,
        append: impl AsyncFnMut(&Provision) -> Result<Offset>,
        report: impl FnMut(Event),
    ) -> Result<Passed> {
        let Answers { agreed, settle } = &answers;
        let settle = *settle;
        let mut output = Output {
            append,
            report,
            left: Vec::new(),
        };
        for entry in plan {
            let removed = agreed.contains(&entry.resource);
            let recorded = match (&entry.change, settle) {
                (Change::Confirm { id, .. }, _) => Some((Action::Create, Some(id), "confirmed")),
                (Change::Import { id }, _) => Some((Action::Import, Some(id), "imported")),
                (Change::Forget { id }, _) => Some((Action::Delete, Some(id), "deleted")),
                (Change::Remove { id: None, .. }, _) => Some((Action::Orphan, None, "orphaned")),
                (Change::Remove { .. }, _) if !removed => Some((Action::Orphan, None, "orphaned")),
                (Change::Pending { .. }, Settle::Forget) => {
                    Some((Action::Orphan, None, "forgotten"))
                }
                (Change::Pending { .. }, Settle::Create) if entry.declared.is_none() => {
                    Some((Action::Orphan, None, "forgotten"))
                }
                _ => None,
            };
            if let Some((action, id, word)) = recorded {
                let provision = Provision {
                    resource: entry.resource.clone(),
                    action,
                    outcome: id.map(|id| Outcome::Done(id.clone())),
                };
                output.append(&provision).await?;
                output.report(Event::Line(
                    entry.resource.clone(),
                    word,
                    entry.change_detail(),
                ));
            }
        }
        let mut pass = Pass {
            accounts: self,
            agreed,
            images,
            assigned: assigned(plan),
            created: BTreeSet::new(),
            restarted: BTreeSet::new(),
            output,
        };
        let phases: Vec<(usize, &Entry)> = plan
            .iter()
            .filter_map(|entry| {
                let removed = agreed.contains(&entry.resource);
                Some((phase(entry, removed, settle)?, entry))
            })
            .collect();
        let mut stopped = None;
        'steps: for index in 0..2 * ORDER.len() {
            let name = step_name(index);
            let mut entries: Vec<&Entry> = phases
                .iter()
                .filter(|(phase, _)| *phase == index)
                .map(|(_, entry)| *entry)
                .collect();
            entries.sort_by_key(|entry| !entry.is_removal());
            for entry in entries {
                if let Err(message) = pass.change(entry).await? {
                    pass.output
                        .report(Event::Line(entry.resource.clone(), "failed", message));
                    let rest: BTreeSet<usize> = phases
                        .iter()
                        .map(|(phase, _)| *phase)
                        .filter(|phase| *phase > index)
                        .collect();
                    let rest: Vec<String> = rest.into_iter().map(step_name).collect();
                    stopped = Some(if rest.is_empty() {
                        format!("stopped at {name}")
                    } else {
                        format!("stopped at {name}: {} did not run", rest.join(", "))
                    });
                    break 'steps;
                }
            }
        }
        Ok(Passed {
            created: pass.created,
            stopped,
            restarted: pass.restarted,
            left: pass.output.left,
        })
    }
}

/// Returns the name of the pass's step `index`: `<provider> <kind>` for the steps that create,
/// and `<provider> <kind> deletion` for those that delete.
fn step_name(index: usize) -> String {
    let count = ORDER.len();
    if index < count {
        let (provider, kind) = ORDER[index];
        format!("{provider} {kind}")
    } else {
        let (provider, kind) = ORDER[2 * count - 1 - index];
        format!("{provider} {kind} deletion")
    }
}

/// Returns the step in which `entry`'s change calls its provider, with `removed` answering its
/// removal and `settle` its pending create, or `None` when it calls none. A kind's creations and
/// changes run in its step of [`ORDER`], its deletions and archivings in the reverse steps after
/// them; a host's machine is deleted in its own step, before its successor is created.
fn phase(entry: &Entry, removed: bool, settle: Settle) -> Option<usize> {
    let deletes = match entry.change {
        Change::Failed(_) if entry.declared.is_none() => true,
        Change::Create { .. }
        | Change::Replace(_)
        | Change::Update(_)
        | Change::Adopt { .. }
        | Change::Failed(_) => false,
        Change::Pending { .. } if settle == Settle::Create && entry.declared.is_some() => false,
        Change::Remove { id: Some(_), .. } if removed => true,
        _ => return None,
    };
    let position = entry.resource.kind.step();
    Some(if deletes && !entry.resource.kind.boots() {
        2 * ORDER.len() - 1 - position
    } else {
        position
    })
}

impl Entry {
    /// Returns the detail of a change recorded without a call.
    fn change_detail(&self) -> String {
        match &self.change {
            Change::Confirm { id, .. } | Change::Import { id } => id.clone(),
            _ => self.detail(),
        }
    }

    /// Returns the provider's id of what the provider holds of it.
    fn held_id(&self) -> String {
        self.held
            .as_ref()
            .map(|held| held.id.clone())
            .unwrap_or_default()
    }
}

/// Returns the fields each resource of `plan` holds as the plan is made.
fn assigned(plan: &[Entry]) -> BTreeMap<Resource, Fields<Json>> {
    plan.iter()
        .filter_map(|entry| Some((entry.resource.clone(), entry.held.as_ref()?.fields.clone())))
        .collect()
}

/// Returns `fields` with each value known: a declared value, or the field `assigned` holds of
/// the resource that assigns it.
fn resolve<'v>(
    assigned: &BTreeMap<Resource, Fields<Json>>,
    fields: impl IntoIterator<Item = (&'v String, &'v Value)>,
) -> Result<Fields<Json>, String> {
    fields
        .into_iter()
        .map(|(field, value)| {
            let value = match value {
                Value::Known(value) => value.clone(),
                Value::Assigned(resource, of) => assigned
                    .get(resource)
                    .and_then(|fields| fields.get(*of))
                    .cloned()
                    .ok_or_else(|| format!("{resource} holds no {of}"))?,
            };
            Ok((field.clone(), value))
        })
        .collect()
}

/// The pass's output: `append` takes each record, `report` each event, and `left` holds the
/// staging whose deletion failed.
struct Output<A, R> {
    append: A,
    report: R,
    left: Vec<String>,
}

impl<A, R> Journal for Output<A, R>
where
    A: AsyncFnMut(&Provision) -> Result<Offset>,
    R: FnMut(Event),
{
    fn append<'a>(&'a mut self, provision: &'a Provision) -> LocalBoxFuture<'a, Result<Offset>> {
        Box::pin((self.append)(provision))
    }

    fn report(&mut self, event: Event) {
        (self.report)(event);
    }

    fn leave(&mut self, left: String) {
        self.left.push(left);
    }
}

/// A pass under way: what it makes changes with, and what it has made.
struct Pass<'a, J> {
    accounts: &'a Accounts,
    /// The resources whose question was agreed to.
    agreed: &'a BTreeSet<Resource>,
    images: &'a BTreeMap<Name, PathBuf>,
    /// Each resource's fields, as held or as its creation assigned them.
    assigned: BTreeMap<Resource, Fields<Json>>,
    /// The hosts whose machine the pass created.
    created: BTreeSet<Name>,
    /// The hosts whose machine the pass updated.
    restarted: BTreeSet<Name>,
    output: J,
}

impl<J: Journal> Pass<'_, J> {
    /// Makes `entry`'s change through its account's client, each call recorded before and after
    /// it, and reports it. Returns the failure's message when the change failed.
    async fn change(&mut self, entry: &Entry) -> Result<Result<(), String>> {
        let resource = &entry.resource;
        if entry.asks() == Some("replace") && !self.agreed.contains(resource) {
            return Ok(Err(String::from(
                "its replacement deletes it, and was not agreed to",
            )));
        }
        let client = match self.accounts.client(resource) {
            Ok(client) => client,
            Err(message) => return Ok(Err(message)),
        };
        let kind = &resource.kind;
        let machine = entry.machine();
        let image = machine
            .and_then(|host| self.images.get(host))
            .map(PathBuf::as_path);
        let host = entry
            .declared
            .as_ref()
            .and_then(|declared| declared.host.as_ref());
        let declared = || match &entry.declared {
            Some(declared) => resolve(&self.assigned, &declared.fields),
            None => Err(String::from("it is created only as declared")),
        };
        let held = entry.held_id();
        let mut cx = Context::new(resource, entry.held.as_ref(), host, image, &mut self.output);
        let (made, created) = match &entry.change {
            Change::Failed(message) => return Ok(Err(message.clone())),
            Change::Create { .. } | Change::Pending { .. } => {
                let fields = match declared() {
                    Ok(fields) => fields,
                    Err(message) => return Ok(Err(message)),
                };
                (
                    client.replace(&mut cx, kind, None, &fields).await?,
                    Some(fields),
                )
            }
            Change::Replace(_) => {
                let fields = match declared() {
                    Ok(fields) => fields,
                    Err(message) => return Ok(Err(message)),
                };
                let made = client.replace(&mut cx, kind, Some(held.as_str()), &fields);
                (made.await?, Some(fields))
            }
            Change::Adopt { id, differences } => {
                let adopted = cx
                    .record(Action::Import, async |cx| client.mark(cx, kind, id).await)
                    .await?;
                if let Err(message) = adopted {
                    return Ok(Err(message));
                }
                cx.line("adopted", id.clone());
                if entry.replaced() {
                    let fields = match declared() {
                        Ok(fields) => fields,
                        Err(message) => return Ok(Err(message)),
                    };
                    (
                        client.replace(&mut cx, kind, Some(id), &fields).await?,
                        Some(fields),
                    )
                } else if differences.is_empty() {
                    return Ok(Ok(()));
                } else {
                    let updated = update(&mut cx, client, id, differences, &self.assigned);
                    (updated.await?, None)
                }
            }
            Change::Update(differences) => {
                let updated = update(&mut cx, client, &held, differences, &self.assigned);
                (updated.await?, None)
            }
            Change::Remove { id: Some(id), .. } if kind.archives() => {
                let archived = Fields::from([(String::from("archived"), Json::from(true))]);
                let updated = cx
                    .record(Action::Update, async |cx| {
                        client.update(cx, kind, id, &archived).await
                    })
                    .await?;
                if let Err(message) = updated {
                    return Ok(Err(message));
                }
                cx.append(Action::Orphan, None).await?;
                cx.line("archived", id.clone());
                return Ok(Ok(()));
            }
            Change::Remove { id: Some(id), .. } => {
                let deleted = cx
                    .record(Action::Delete, async |cx| client.delete(cx, kind, id).await)
                    .await?;
                if deleted.is_ok() {
                    cx.line("deleted", String::new());
                }
                return Ok(deleted.map(drop));
            }
            _ => return Ok(Ok(())),
        };
        let Done { assigned, .. } = match made {
            Ok(done) => done,
            Err(message) => return Ok(Err(message)),
        };
        match created {
            Some(fields) => {
                let detail = fields
                    .iter()
                    .chain(&assigned)
                    .map(|(field, value)| format!("{field}: {}", text(value)))
                    .collect::<Vec<_>>()
                    .join(", ");
                cx.line("created", detail);
                self.assigned
                    .entry(resource.clone())
                    .or_default()
                    .extend(assigned);
                self.created.extend(machine.cloned());
            }
            None => {
                self.restarted.extend(machine.cloned());
            }
        }
        Ok(Ok(()))
    }
}

/// Sets the declared fields of `cx`'s resource, held as `id`, that `differences` names, each
/// resolved against `assigned`, and reports them.
async fn update(
    cx: &mut Context<'_, ()>,
    client: &dyn DynProvider,
    id: &str,
    differences: &[Difference],
    assigned: &BTreeMap<Resource, Fields<Json>>,
) -> Made {
    let changed = differences
        .iter()
        .map(|difference| (&difference.field, &difference.declared));
    let fields = match resolve(assigned, changed) {
        Ok(fields) => fields,
        Err(message) => return Ok(Err(message)),
    };
    let resource: &Resource = cx.resource;
    let kind = &resource.kind;
    let updated = cx
        .record(Action::Update, async |cx| {
            client.update(cx, kind, id, &fields).await
        })
        .await?;
    if updated.is_ok() {
        let detail = differences
            .iter()
            .map(|difference| format!("{}: {}", difference.field, difference.declared))
            .collect::<Vec<_>>()
            .join(", ");
        cx.line("updated", detail);
    }
    Ok(updated)
}

#[cfg(test)]
mod tests;
