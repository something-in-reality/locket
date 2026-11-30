//! [`Accounts`]: the declared accounts with their tokens opened, which read what each account
//! holds and make the plan's changes in one pass.
//!
//! The pass first records what needs no call: confirmations, imports, deletions already done at the
//! provider, and orphanings. Then it runs one step for each kind in the order of
//! [`Step`](crate::kind::Step), creating, adopting, updating and replacing, then one for each kind
//! in reverse, deleting: addresses, instances, firewall rules, Cloudflare's, GitHub's, Resend's and
//! Google Workspace's kinds, then their deletions back to the firewall rules' and the addresses'. A host's machine is
//! deleted in its own step, before its successor is created. So a record stands only over an
//! address that stands, and one host's seed runs on one machine. Each call appends its `Provision`,
//! is made through the account's [`DynProvider`], and appends the outcome. The first change that
//! fails stops the pass.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::{LocalBoxFuture, join_all};
use identity::Name;
use log::Offset;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::Value as Json;

use crate::declaration::{Declaration, File};
use crate::error::{Error, Result};
use crate::http::{Call, Failure};
use crate::kind::{Exists, Phase, Removal};
use crate::plan::{Change, Difference, Entry, Fields, Held, Plan, Question, Value, text};
use crate::provider::{Context, Done, DynProvider, Journal, Made, Stop};
use crate::record::{Action, Kind, Outcome, Provider, Provision, Provisions, Resource};
use crate::{cloudflare, github, google, google_workspace, resend};

/// How long an account has to answer its listing.
const READ: Duration = Duration::from_secs(60);

/// The declared accounts, each with its token opened, or why it could not be, and the
/// declaration they hold.
#[derive(Debug)]
pub struct Accounts {
    clients: BTreeMap<(Provider, String), Call<Box<dyn DynProvider>>>,
    declaration: Declaration,
}

/// The answers a person gave to the plan's questions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answers {
    /// Each resource whose [`Question`] was agreed to: a removal deleted, or archived for a
    /// repository, and a replacement deleted and created again. Any other removal is orphaned,
    /// and any other replacement fails its step.
    pub agreed: BTreeSet<Resource>,
    /// The answer to [`Question::Settle`].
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
    /// Opens each account's client with its provider's token, which `token` returns opened, once
    /// per provider, or says why it fails to open. An account whose provider's token fails, or
    /// fails to read as its provider's credential, is held with why, and its step fails.
    #[must_use]
    pub fn open<E: std::error::Error>(
        &self,
        mut token: impl FnMut(Provider) -> Result<SecretString, E>,
    ) -> Accounts {
        let mut tokens = BTreeMap::new();
        let clients = self
            .accounts
            .iter()
            .map(|(key, file)| {
                let (provider, account) = key;
                let token = tokens
                    .entry(*provider)
                    .or_insert_with(|| token(*provider).map_err(|error| refused(&error)));
                let opened = token.clone().and_then(|token| {
                    let mark = self.mark.clone();
                    let text = token.expose_secret();
                    let bearer = || SecretString::from(text.trim().to_owned());
                    let client: Box<dyn DynProvider> = match file {
                        File::Google(file) => Box::new(
                            google::Client::new(file, text, mark)
                                .map_err(|error| refused(&error))?,
                        ),
                        File::Cloudflare(_) => {
                            Box::new(cloudflare::Client::new(account, bearer(), mark))
                        }
                        File::Github(_) => Box::new(github::Client::new(account, bearer())),
                        File::Resend(_) => Box::new(resend::Client::new(account, bearer())),
                        File::GoogleWorkspace(file) => Box::new(
                            google_workspace::Client::new(account, file, text)
                                .map_err(|error| refused(&error))?,
                        ),
                    };
                    Ok(client)
                });
                (key.clone(), opened)
            })
            .collect();
        Accounts {
            clients,
            declaration: self.clone(),
        }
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
                    .map(|why| (*provider, account.as_str(), why.message()))
            })
    }

    /// Lists what each account holds, the accounts at once, each within its bound: the kinds it
    /// declares or derives and those `provisions` holds of it, so a resource the cluster owns and
    /// the listing lacks is gone.
    pub(crate) async fn read(&self, provisions: &Provisions) -> Held {
        let scope = &self.declaration.scope();
        let reads = self.clients.iter().map(|(key, client)| async move {
            let (provider, account) = key;
            let declared = scope.get(key).into_iter().flatten();
            let owned = provisions
                .iter()
                .map(|(resource, _)| resource)
                .filter(|resource| {
                    resource.account == *account && resource.kind.provider() == *provider
                })
                .map(|resource| &resource.kind);
            let scope: Vec<&Kind> = declared.chain(owned).collect();
            let read = async {
                match client {
                    Err(failure) => Err(failure.clone()),
                    Ok(client) => client.read(&scope).await,
                }
            };
            let read = tokio::time::timeout(READ, read).await.unwrap_or_else(|_| {
                Err(Failure::Unknown(format!(
                    "did not answer within {} s",
                    READ.as_secs()
                )))
            });
            (key.clone(), read)
        });
        join_all(reads).await.into_iter().collect()
    }

    /// Reads each account against what `provisions` owns, and returns the plan of the declaration,
    /// with each host `replace` names replaced.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when `replace` names a host without an instance.
    pub async fn plan(&self, provisions: &Provisions, replace: &BTreeSet<Name>) -> Result<Plan> {
        let declared = self.declaration.declared(replace)?;
        let held = self.read(provisions).await;
        Ok(Plan::new(&declared, provisions, &held))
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
    fn client(&self, resource: &Resource) -> Call<&dyn DynProvider> {
        let key = (resource.kind.provider(), resource.account.clone());
        match self.clients.get(&key) {
            Some(Ok(client)) => Ok(client.as_ref()),
            Some(Err(failure)) => Err(failure.clone()),
            None => Err(Failure::Refused(String::from(
                "its account is no longer declared",
            ))),
        }
    }

    /// Returns the last `lines` lines of the first serial port of `host`'s machine, as the
    /// declaration declares it.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when `host` declares no instance, and [`Error::Call`] with the
    /// provider's refusal, or why it did not answer, when the output cannot be read.
    pub async fn serial_output(&self, host: &Name, lines: usize) -> Result<String> {
        let declared = self.declaration.declared(&BTreeSet::new())?;
        let (resource, declared) = declared
            .iter()
            .find(|(resource, declared)| {
                resource.kind.boots() && declared.host.as_ref() == Some(host)
            })
            .ok_or_else(|| Error::declared(format!("host `{host}` declares no instance")))?;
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
            .await?;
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
        plan: &Plan,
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
                (
                    Change::Unchanged
                    | Change::Adopt { .. }
                    | Change::Create { .. }
                    | Change::Update(_)
                    | Change::Replace(_)
                    | Change::Remove { .. }
                    | Change::Pending { .. }
                    | Change::Failed(_)
                    | Change::Unmanaged,
                    _,
                ) => None,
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
        let mut phases: BTreeMap<Phase, Vec<&Entry>> = BTreeMap::new();
        for entry in plan {
            let removed = agreed.contains(&entry.resource);
            if let Some(phase) = phase(entry, removed, settle) {
                phases.entry(phase).or_default().push(entry);
            }
        }
        for entries in phases.values_mut() {
            entries.sort_by_key(|entry| !matches!(entry.change, Change::Remove { .. }));
        }
        let mut stopped = None;
        'phases: for (phase, entries) in &phases {
            for entry in entries {
                let failure = match pass.change(entry).await {
                    Ok(()) => continue,
                    Err(Stop::Failed(failure)) => failure,
                    Err(Stop::Append(error)) => return Err(error),
                };
                let detail = failure.to_string();
                pass.output
                    .report(Event::Line(entry.resource.clone(), "failed", detail));
                let rest: Vec<String> = phases
                    .range((Excluded(*phase), Unbounded))
                    .map(|(phase, _)| phase.to_string())
                    .collect();
                stopped = Some(if rest.is_empty() {
                    format!("stopped at {phase}")
                } else {
                    format!("stopped at {phase}: {} did not run", rest.join(", "))
                });
                break 'phases;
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

/// Returns the refusal of an account whose token fails: `error` and each of its sources.
fn refused(error: &dyn std::error::Error) -> Failure {
    let chain = std::iter::successors(Some(error), |error| error.source());
    Failure::Refused(
        chain
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": "),
    )
}

/// Returns the phase in which `entry`'s change calls its provider, with `removed` answering its
/// removal and `settle` its pending create, or `None` when it calls none. A kind's creations and
/// changes run in its step, its deletions and archivings in its step's deletion, unless its
/// removal is [`Removal::DeleteFirst`].
fn phase(entry: &Entry, removed: bool, settle: Settle) -> Option<Phase> {
    let deletes = match entry.change {
        Change::Failed(_) if entry.declared.is_none() => true,
        Change::Create { .. }
        | Change::Replace(_)
        | Change::Update(_)
        | Change::Adopt { .. }
        | Change::Failed(_) => false,
        Change::Pending { .. } if settle == Settle::Create && entry.declared.is_some() => false,
        Change::Remove { id: Some(_), .. } if removed => true,
        Change::Unchanged
        | Change::Confirm { .. }
        | Change::Import { .. }
        | Change::Remove { .. }
        | Change::Forget { .. }
        | Change::Pending { .. }
        | Change::Unmanaged => return None,
    };
    let info = entry.resource.kind.info();
    Some(
        if deletes && info.exists != Exists::OnRequest(Removal::DeleteFirst) {
            Phase::Deletion(Reverse(info.step))
        } else {
            Phase::Step(info.step)
        },
    )
}

impl Entry {
    /// Returns the detail of a change recorded without a call.
    fn change_detail(&self) -> String {
        match &self.change {
            Change::Confirm { id, .. } | Change::Import { id } => id.clone(),
            Change::Unchanged
            | Change::Adopt { .. }
            | Change::Create { .. }
            | Change::Update(_)
            | Change::Replace(_)
            | Change::Remove { .. }
            | Change::Forget { .. }
            | Change::Pending { .. }
            | Change::Failed(_)
            | Change::Unmanaged => self.detail(),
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
fn assigned(plan: &Plan) -> BTreeMap<Resource, Fields<Json>> {
    plan.entries()
        .iter()
        .filter_map(|entry| Some((entry.resource.clone(), entry.held.as_ref()?.fields.clone())))
        .collect()
}

/// Returns `fields` with each value known: a declared value, or the field `assigned` holds of
/// the resource that assigns it.
fn resolve<'v>(
    assigned: &BTreeMap<Resource, Fields<Json>>,
    fields: impl IntoIterator<Item = (&'v String, &'v Value)>,
) -> Call<Fields<Json>> {
    fields
        .into_iter()
        .map(|(field, value)| {
            let value = match value {
                Value::Known(value) => value.clone(),
                Value::Assigned(resource, of) => assigned
                    .get(resource)
                    .and_then(|fields| fields.get(*of))
                    .cloned()
                    .ok_or_else(|| Failure::Refused(format!("{resource} holds no {of}")))?,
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
    /// it, and reports it.
    async fn change(&mut self, entry: &Entry) -> Result<(), Stop> {
        let resource = &entry.resource;
        let replace = matches!(entry.question(), Some(Question::Replace(_)));
        if replace && !self.agreed.contains(resource) {
            return Err(Failure::Refused(String::from(
                "its replacement deletes it, and was not agreed to",
            ))
            .into());
        }
        let client = self.accounts.client(resource)?;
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
            None => Err(Failure::Refused(String::from(
                "it is created only as declared",
            ))),
        };
        let held = entry.held_id();
        let mut cx = Context::new(resource, entry.held.as_ref(), host, image, &mut self.output);
        let (made, created) = match &entry.change {
            Change::Failed(failure) => return Err(failure.clone().into()),
            Change::Create { .. } | Change::Pending { .. } => {
                let fields = declared()?;
                (
                    client.replace(&mut cx, kind, None, &fields).await?,
                    Some(fields),
                )
            }
            Change::Replace(_) => {
                let fields = declared()?;
                let made = client.replace(&mut cx, kind, Some(held.as_str()), &fields);
                (made.await?, Some(fields))
            }
            Change::Adopt { id, differences } => {
                cx.record(Action::Import, async |cx| client.mark(cx, kind, id).await)
                    .await?;
                cx.line("adopted", id.clone());
                if entry.replaced() {
                    let fields = declared()?;
                    (
                        client.replace(&mut cx, kind, Some(id), &fields).await?,
                        Some(fields),
                    )
                } else if differences.is_empty() {
                    return Ok(());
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
                cx.record(Action::Update, async |cx| {
                    client.update(cx, kind, id, &archived).await
                })
                .await?;
                cx.append(Action::Orphan, None).await?;
                cx.line("archived", id.clone());
                return Ok(());
            }
            Change::Remove { id: Some(id), .. } => {
                cx.record(Action::Delete, async |cx| client.delete(cx, kind, id).await)
                    .await?;
                cx.line("deleted", String::new());
                return Ok(());
            }
            Change::Unchanged
            | Change::Confirm { .. }
            | Change::Import { .. }
            | Change::Remove { id: None, .. }
            | Change::Forget { .. }
            | Change::Unmanaged => return Ok(()),
        };
        let Done { assigned, .. } = made;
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
        Ok(())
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
    let fields = resolve(assigned, changed)?;
    let resource: &Resource = cx.resource;
    let kind = &resource.kind;
    let updated = cx
        .record(Action::Update, async |cx| {
            client.update(cx, kind, id, &fields).await
        })
        .await?;
    let detail = differences
        .iter()
        .map(|difference| format!("{}: {}", difference.field, difference.declared))
        .collect::<Vec<_>>()
        .join(", ");
    cx.line("updated", detail);
    Ok(updated)
}

#[cfg(test)]
mod tests;
