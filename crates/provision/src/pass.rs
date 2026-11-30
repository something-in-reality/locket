//! [`Accounts`]: the declared accounts with their tokens opened, which read what each account
//! holds and make the plan's changes in one pass.
//!
//! The pass first records what needs no call: confirmations, imports, deletions already done at
//! the provider, and orphanings. Then it runs one step for each kind of [`ORDER`] in order,
//! creating, adopting, updating and replacing, then one for each kind in reverse, deleting:
//! addresses, instances, firewall rules, Cloudflare's, GitHub's and Resend's kinds, then their
//! deletions back to the firewall rules' and the addresses'. An instance is deleted in its own
//! step, before its successor is created. So a record stands only over an address that stands,
//! and one host's seed runs on one machine. Each change appends its `Provision`, makes the call,
//! and appends the outcome. The first change that fails stops the pass.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::join_all;
use identity::{Format as _, Name, Root, Sealed, Seed};
use log::Offset;
use secrecy::SecretString;
use serde_json::Value as Json;

use crate::api::Api;
use crate::declaration::{Declaration, File};
use crate::error::{Error, Result};
use crate::http::{Call, Failure};
use crate::plan::{Change, Difference, Entry, Fields, Held, Listed, Value, text};
use crate::record::{Action, Kind, ORDER, Outcome, Provider, Provision, Provisions, Resource};
use crate::{cloudflare, github, google, resend};

/// How long an account has to answer its listing.
const READ: Duration = Duration::from_secs(60);

/// One account's client.
#[derive(Debug, Clone)]
enum Client {
    /// A Google project's.
    Google(google::Client),
    /// A Cloudflare account's.
    Cloudflare(cloudflare::Client),
    /// A GitHub account's.
    Github(github::Client),
    /// A Resend account's.
    Resend(resend::Client),
}

/// The failure of a call of a kind on another provider's client.
fn mismatch() -> Failure {
    Failure::Refused(String::from("its kind is not its account's"))
}

impl Client {
    /// Lists what the account holds of the kinds it declares, and of `owned`, the kinds the
    /// cluster owns or has begun to create in it.
    async fn read(&self, owned: &[&Kind]) -> Call<Vec<Listed>> {
        match self {
            Client::Google(client) => client.read().await,
            Client::Cloudflare(client) => {
                let owned: Vec<&cloudflare::Kind> = owned
                    .iter()
                    .filter_map(|kind| match kind {
                        Kind::Cloudflare(kind) => Some(kind),
                        _ => None,
                    })
                    .collect();
                client.read(&owned).await
            }
            Client::Github(client) => {
                let owned: Vec<&github::Kind> = owned
                    .iter()
                    .filter_map(|kind| match kind {
                        Kind::Github(kind) => Some(kind),
                        _ => None,
                    })
                    .collect();
                client.read(&owned).await
            }
            Client::Resend(client) => client.read(&[]).await,
        }
    }

    /// Creates `kind` with `fields` and returns its id.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<String> {
        match (self, kind) {
            (Client::Cloudflare(client), Kind::Cloudflare(kind)) => {
                client.create(kind, fields).await
            }
            (Client::Github(client), Kind::Github(kind)) => client.create(kind, fields).await,
            (Client::Resend(client), Kind::Resend(kind)) => client.create(kind, fields).await,
            _ => Err(mismatch()),
        }
    }

    /// Sets `fields` of `kind`, held as `id`, and returns its id.
    async fn update(&self, kind: &Kind, id: &str, fields: &Fields<Json>) -> Call<String> {
        match (self, kind) {
            (Client::Cloudflare(client), Kind::Cloudflare(kind)) => {
                client.update(kind, id, fields).await
            }
            (Client::Github(client), Kind::Github(kind)) => client.update(kind, id, fields).await,
            (Client::Resend(client), Kind::Resend(kind)) => client.update(kind, id, fields).await,
            _ => Err(mismatch()),
        }
    }

    /// Writes the cluster's id on `kind`, held as `id`, where its kind holds one, and returns its
    /// id.
    async fn mark(&self, kind: &Kind, id: &str) -> Call<String> {
        match (self, kind) {
            (Client::Cloudflare(client), Kind::Cloudflare(kind)) => client.mark(kind, id).await,
            (Client::Github(client), Kind::Github(kind)) => client.mark(kind, id).await,
            (Client::Resend(client), Kind::Resend(kind)) => client.mark(kind, id).await,
            (Client::Google(_), Kind::Google(_)) => Ok(id.to_owned()),
            _ => Err(mismatch()),
        }
    }

    /// Deletes `kind`, held as `id`.
    async fn delete(&self, kind: &Kind, id: &str) -> Call<String> {
        match (self, kind) {
            (Client::Cloudflare(client), Kind::Cloudflare(kind)) => client.delete(kind, id).await,
            (Client::Github(client), Kind::Github(kind)) => client.delete(kind, id).await,
            (Client::Resend(client), Kind::Resend(kind)) => client.delete(kind, id).await,
            _ => Err(mismatch()),
        }
    }
}

/// The declared accounts, each with its token opened, or why it could not be.
#[derive(Debug)]
pub struct Accounts {
    clients: BTreeMap<(Provider, String), Result<Client, String>>,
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

/// What a pass did: the hosts whose instance it created or restarted, the step it stopped at with the
/// steps that did not run, and the staging it left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Passed {
    /// The hosts whose instance the pass created.
    pub created: BTreeSet<Name>,
    /// Where the pass stopped, and the steps that did not run.
    pub stopped: Option<String>,
    /// The hosts whose instance the pass restarted to set its machine type.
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
                let opened = || -> Result<Client> {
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
                            Client::Google(google::Client::new(file, text, mark).map_err(
                                |message| Error::Token {
                                    path: path.clone(),
                                    message,
                                },
                            )?)
                        }
                        File::Cloudflare(file) => {
                            Client::Cloudflare(cloudflare::Client::new(file, bearer(), mark))
                        }
                        File::Github(file) => Client::Github(github::Client::new(file, bearer())),
                        File::Resend(file) => Client::Resend(resend::Client::new(file, bearer())),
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

    /// Deletes the staging a run left in each Google project: every image and bucket that bears
    /// the cluster's label. Returns a note of each deletion, and of each project that could not
    /// be swept.
    pub async fn sweep(&self) -> Vec<String> {
        let mut notes = Vec::new();
        for ((provider, account), client) in &self.clients {
            let Ok(Client::Google(client)) = client else {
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
    fn client(&self, resource: &Resource) -> Call<&Client> {
        let key = (resource.kind.provider(), resource.account.clone());
        match self.clients.get(&key) {
            Some(Ok(client)) => Ok(client),
            Some(Err(message)) => Err(Failure::Refused(message.clone())),
            None => Err(Failure::Refused(String::from(
                "its account is no longer declared",
            ))),
        }
    }

    /// Returns the last `lines` lines of the first serial port of `host`'s instance.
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
        let instance = declaration
            .google(host)
            .ok_or_else(|| format!("host `{host}` declares no instance"))?;
        let resource = instance_resource(declaration, host)
            .ok_or_else(|| format!("host `{host}` has no Google account"))?;
        let Ok(Client::Google(client)) = self.client(&resource) else {
            return Err(String::from("its account could not be opened"));
        };
        let name = google::name(declaration.cluster(), host);
        let output = client
            .serial_output(&instance.zone, &name)
            .await
            .map_err(|failure| failure.message().to_owned())?;
        let all: Vec<&str> = output.lines().collect();
        Ok(all[all.len().saturating_sub(lines)..].join("\n"))
    }

    /// Makes the changes of `plan`, a plan of `declaration`, with `answers` to its questions and
    /// its pending creates. An instance is created from the stamped disk
    /// `images` holds for its host. Each change appends through `append`, which appends
    /// conditionally on the topic's newest record, and `report` hears each line and note.
    ///
    /// # Errors
    ///
    /// What `append` returns when an append fails; the pass stops there.
    pub async fn pass(
        &self,
        declaration: &Declaration,
        plan: &[Entry],
        answers: Answers,
        images: &BTreeMap<Name, PathBuf>,
        mut append: impl AsyncFnMut(&Provision) -> Result<Offset>,
        mut report: impl FnMut(Event),
    ) -> Result<Passed> {
        let Answers { agreed, settle } = &answers;
        let settle = *settle;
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
                append(&provision).await?;
                report(Event::Line(
                    entry.resource.clone(),
                    word,
                    entry.change_detail(),
                ));
            }
        }
        let mut pass = Pass {
            accounts: self,
            declaration,
            agreed,
            images,
            assigned: assigned(plan),
            passed: Passed::default(),
        };
        let phases: Vec<(usize, &Entry)> = plan
            .iter()
            .filter_map(|entry| {
                let removed = agreed.contains(&entry.resource);
                Some((phase(entry, removed, settle)?, entry))
            })
            .collect();
        for index in 0..2 * ORDER.len() {
            let name = step_name(index);
            let mut entries: Vec<&Entry> = phases
                .iter()
                .filter(|(phase, _)| *phase == index)
                .map(|(_, entry)| *entry)
                .collect();
            entries.sort_by_key(|entry| !entry.is_removal());
            for entry in entries {
                if let Err(message) = pass.change(entry, &mut append, &mut report).await? {
                    report(Event::Line(entry.resource.clone(), "failed", message));
                    let rest: BTreeSet<usize> = phases
                        .iter()
                        .map(|(phase, _)| *phase)
                        .filter(|phase| *phase > index)
                        .collect();
                    let rest: Vec<String> = rest.into_iter().map(step_name).collect();
                    pass.passed.stopped = Some(if rest.is_empty() {
                        format!("stopped at {name}")
                    } else {
                        format!("stopped at {name}: {} did not run", rest.join(", "))
                    });
                    return Ok(pass.passed);
                }
            }
        }
        Ok(pass.passed)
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
/// them; an instance is deleted in its own step, before its successor is created.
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
    let instance = matches!(
        entry.resource.kind,
        Kind::Google(google::Kind::Instance { .. })
    );
    Some(if deletes && !instance {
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

/// Returns the resource of `host`'s instance.
fn instance_resource(declaration: &Declaration, host: &Name) -> Option<Resource> {
    let account = declaration
        .accounts
        .keys()
        .find(|(provider, _)| *provider == Provider::Google)?;
    Some(Resource {
        account: account.1.clone(),
        kind: Kind::Google(google::Kind::Instance {
            name: google::name(declaration.cluster(), host),
        }),
    })
}

/// Returns the address each address of `plan` holds as the plan is made.
fn assigned(plan: &[Entry]) -> BTreeMap<Resource, String> {
    plan.iter()
        .filter(|entry| {
            matches!(
                entry.resource.kind,
                Kind::Google(google::Kind::Address { .. })
            )
        })
        .filter_map(|entry| {
            let held = entry.held.as_ref()?;
            let address = held.fields.get(google::ADDRESS)?.as_str()?;
            Some((entry.resource.clone(), address.to_owned()))
        })
        .collect()
}

/// A pass under way: what it makes changes with, and what it has made.
struct Pass<'a> {
    accounts: &'a Accounts,
    declaration: &'a Declaration,
    /// The resources whose question was agreed to.
    agreed: &'a BTreeSet<Resource>,
    images: &'a BTreeMap<Name, PathBuf>,
    /// Each address's IPv4 address, as held or as its creation assigned it.
    assigned: BTreeMap<Resource, String>,
    passed: Passed,
}

impl Pass<'_> {
    /// Makes `entry`'s change: appends its `Provision`, calls the provider, appends the outcome,
    /// and reports it. Returns the failure's message when the change failed.
    async fn change(
        &mut self,
        entry: &Entry,
        append: &mut impl AsyncFnMut(&Provision) -> Result<Offset>,
        report: &mut impl FnMut(Event),
    ) -> Result<Result<(), String>> {
        let resource = &entry.resource;
        if entry.asks() == Some("replace") && !self.agreed.contains(resource) {
            return Ok(Err(String::from(
                "its replacement deletes it, and was not agreed to",
            )));
        }
        let client = match self.accounts.client(resource) {
            Ok(client) => client,
            Err(failure) => return Ok(Err(failure.message().to_owned())),
        };
        match (&entry.change, client) {
            (Change::Failed(message), _) => Ok(Err(message.clone())),
            (Change::Create { .. } | Change::Pending { .. }, client) => {
                self.create(entry, client, append, report).await
            }
            (Change::Replace(_), client) => self.replace(entry, client, append, report).await,
            (Change::Adopt { id, differences }, client) => {
                let adopted = call(resource, Action::Import, append, async |_: String| {
                    client.mark(&resource.kind, id).await
                })
                .await?;
                if let Err(message) = adopted {
                    return Ok(Err(message));
                }
                report(Event::Line(resource.clone(), "adopted", id.clone()));
                let replaced = differences
                    .iter()
                    .any(|difference| crate::plan::replaces(&resource.kind, &difference.field));
                if replaced {
                    self.replace(entry, client, append, report).await
                } else if differences.is_empty() {
                    Ok(Ok(()))
                } else {
                    self.update(entry, client, differences, append, report)
                        .await
                }
            }
            (Change::Update(differences), client) => {
                self.update(entry, client, differences, append, report)
                    .await
            }
            (Change::Remove { id: Some(id), .. }, client) => {
                let id = id.clone();
                let deleted = match (client, &resource.kind) {
                    (Client::Google(client), Kind::Google(google::Kind::Instance { name })) => {
                        let zone = held_field(entry, "zone");
                        call(
                            resource,
                            Action::Delete,
                            append,
                            async |request_id: String| {
                                client.delete_instance(&zone, name, &request_id).await
                            },
                        )
                        .await?
                    }
                    (
                        Client::Google(client),
                        Kind::Google(google::Kind::Address { region, name }),
                    ) => {
                        call(
                            resource,
                            Action::Delete,
                            append,
                            async |request_id: String| {
                                client.delete_address(region, name, &request_id).await
                            },
                        )
                        .await?
                    }
                    (Client::Google(client), Kind::Google(google::Kind::Firewall { name })) => {
                        call(
                            resource,
                            Action::Delete,
                            append,
                            async |request_id: String| {
                                client.delete_firewall(name, &request_id).await
                            },
                        )
                        .await?
                    }
                    (client, kind) if kind.archives() => {
                        return self.archive(entry, client, &id, append, report).await;
                    }
                    (client, kind) => {
                        call(resource, Action::Delete, append, async |_: String| {
                            client.delete(kind, &id).await
                        })
                        .await?
                    }
                };
                Ok(
                    deleted
                        .map(|_| report(Event::Line(resource.clone(), "deleted", String::new()))),
                )
            }
            _ => Ok(Ok(())),
        }
    }

    /// Archives `entry`'s removed resource, held as `id`, then ends the cluster's ownership of
    /// it.
    async fn archive(
        &mut self,
        entry: &Entry,
        client: &Client,
        id: &str,
        append: &mut impl AsyncFnMut(&Provision) -> Result<Offset>,
        report: &mut impl FnMut(Event),
    ) -> Result<Result<(), String>> {
        let resource = &entry.resource;
        let archived = Fields::from([(String::from("archived"), Json::from(true))]);
        let updated = call(resource, Action::Update, append, async |_: String| {
            client.update(&resource.kind, id, &archived).await
        })
        .await?;
        if let Err(message) = updated {
            return Ok(Err(message));
        }
        let orphan = Provision {
            resource: resource.clone(),
            action: Action::Orphan,
            outcome: None,
        };
        append(&orphan).await?;
        report(Event::Line(resource.clone(), "archived", id.to_owned()));
        Ok(Ok(()))
    }

    /// Deletes `entry`'s resource, then creates it as declared: an instance from its image, staged
    /// while the old one runs.
    async fn replace(
        &mut self,
        entry: &Entry,
        client: &Client,
        append: &mut impl AsyncFnMut(&Provision) -> Result<Offset>,
        report: &mut impl FnMut(Event),
    ) -> Result<Result<(), String>> {
        let resource = &entry.resource;
        if let Client::Google(client) = client {
            let Some(image) = self.stage(entry, client, report).await else {
                return Ok(Err(String::from("staging the image failed")));
            };
            let zone = held_field(entry, "zone");
            let name = instance_name(resource);
            let deleted = call(
                resource,
                Action::Delete,
                append,
                async |request_id: String| client.delete_instance(&zone, &name, &request_id).await,
            )
            .await?;
            if let Err(message) = deleted {
                self.delete_image(client, &image).await;
                return Ok(Err(message));
            }
            report(Event::Line(
                resource.clone(),
                "deleted",
                String::from("its disk with it"),
            ));
            return self
                .create_instance(entry, client, image, append, report)
                .await;
        }
        let id = entry.held_id();
        let deleted = call(resource, Action::Delete, append, async |_: String| {
            client.delete(&resource.kind, &id).await
        })
        .await?;
        if let Err(message) = deleted {
            return Ok(Err(message));
        }
        report(Event::Line(resource.clone(), "deleted", id));
        self.create(entry, client, append, report).await
    }

    /// Sets the declared fields of `entry`'s resource that `differences` names.
    async fn update(
        &mut self,
        entry: &Entry,
        client: &Client,
        differences: &[Difference],
        append: &mut impl AsyncFnMut(&Provision) -> Result<Offset>,
        report: &mut impl FnMut(Event),
    ) -> Result<Result<(), String>> {
        let resource = &entry.resource;
        let updated = match (client, &resource.kind) {
            (Client::Google(client), Kind::Google(google::Kind::Instance { name })) => {
                let zone = held_field(entry, "zone");
                let Some(instance) = entry
                    .declared
                    .as_ref()
                    .and_then(|declared| declared.host.as_ref())
                    .and_then(|host| self.declaration.google(host))
                else {
                    return Ok(Err(String::from(
                        "an instance is updated only as a host declares it",
                    )));
                };
                call(
                    resource,
                    Action::Update,
                    append,
                    async |request_id: String| {
                        client
                            .update_instance(&zone, name, instance, &request_id)
                            .await
                    },
                )
                .await?
            }
            (Client::Google(_), _) => Err(String::from("its kind holds no field to update")),
            (client, kind) => {
                let fields = match self.resolve(
                    differences
                        .iter()
                        .map(|difference| (&difference.field, &difference.declared)),
                ) {
                    Ok(fields) => fields,
                    Err(message) => return Ok(Err(message)),
                };
                let id = entry.held_id();
                call(resource, Action::Update, append, async |_: String| {
                    client.update(kind, &id, &fields).await
                })
                .await?
            }
        };
        if updated.is_ok()
            && let (Kind::Google(google::Kind::Instance { .. }), Some(declared)) =
                (&resource.kind, &entry.declared)
            && let Some(host) = &declared.host
        {
            self.passed.restarted.insert(host.clone());
        }
        Ok(updated.map(|_| {
            let detail = differences
                .iter()
                .map(|difference| format!("{}: {}", difference.field, difference.declared))
                .collect::<Vec<_>>()
                .join(", ");
            report(Event::Line(resource.clone(), "updated", detail));
        }))
    }

    /// Creates `entry`'s resource.
    async fn create(
        &mut self,
        entry: &Entry,
        client: &Client,
        append: &mut impl AsyncFnMut(&Provision) -> Result<Offset>,
        report: &mut impl FnMut(Event),
    ) -> Result<Result<(), String>> {
        let resource = &entry.resource;
        let created = match (client, &resource.kind) {
            (Client::Google(client), Kind::Google(google::Kind::Address { region, name })) => {
                let mut assigned = None;
                let created = call(
                    resource,
                    Action::Create,
                    append,
                    async |request_id: String| {
                        let (id, address) =
                            client.create_address(region, name, &request_id).await?;
                        assigned = Some(address);
                        Ok(id)
                    },
                )
                .await?;
                if let Some(address) = assigned {
                    self.assigned.insert(resource.clone(), address.clone());
                    report(Event::Line(resource.clone(), "created", address));
                    return Ok(Ok(()));
                }
                created
            }
            (Client::Google(client), Kind::Google(google::Kind::Instance { .. })) => {
                let Some(image) = self.stage(entry, client, report).await else {
                    return Ok(Err(String::from("staging the image failed")));
                };
                return self
                    .create_instance(entry, client, image, append, report)
                    .await;
            }
            (Client::Google(client), Kind::Google(google::Kind::Firewall { name })) => {
                call(
                    resource,
                    Action::Create,
                    append,
                    async |request_id: String| client.create_firewall(name, &request_id).await,
                )
                .await?
            }
            (Client::Google(_), _) => Err(String::from("its kind is not its account's")),
            (client, kind) => {
                let Some(declared) = &entry.declared else {
                    return Ok(Err(String::from("it is created only as declared")));
                };
                let fields = match self.resolve(declared.fields.iter()) {
                    Ok(fields) => fields,
                    Err(message) => return Ok(Err(message)),
                };
                let created = call(resource, Action::Create, append, async |_: String| {
                    client.create(kind, &fields).await
                })
                .await?;
                let detail = fields
                    .iter()
                    .map(|(field, value)| format!("{field}: {}", text(value)))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Ok(
                    created.map(|_| report(Event::Line(resource.clone(), "created", detail)))
                );
            }
        };
        Ok(created.map(|id| report(Event::Line(resource.clone(), "created", id))))
    }

    /// Stages the image of `entry`'s host, reporting each part, and returns it, or `None` after
    /// reporting why it failed.
    async fn stage(
        &mut self,
        entry: &Entry,
        client: &google::Client,
        report: &mut impl FnMut(Event),
    ) -> Option<google::Image> {
        let host = entry.declared.as_ref()?.host.as_ref()?;
        let instance = self.declaration.google(host)?;
        let Some(raw) = self.images.get(host) else {
            report(Event::Note(format!(
                "no stamped image of host `{host}` was given"
            )));
            return None;
        };
        let mut random = [0u8; 4];
        getrandom::fill(&mut random).ok()?;
        let image = format!(
            "{}-{}",
            instance_name(&entry.resource),
            data_encoding::HEXLOWER.encode(&random)
        );
        let region = google::region(&instance.zone)?;
        report(Event::Note(format!(
            "staging host `{host}`'s image as {image}: packing, uploading through a bucket, and \
             importing"
        )));
        let (staged, left) = client.stage(raw, &image, region).await;
        self.passed.left.extend(left);
        match staged {
            Ok(image) => {
                report(Event::Note(format!(
                    "the image {} is ready; deleted the upload and its bucket",
                    image.0
                )));
                Some(image)
            }
            Err(failure) => {
                report(Event::Note(format!(
                    "staging the image: {}",
                    failure.message()
                )));
                None
            }
        }
    }

    /// Creates `entry`'s instance from `image`, then deletes the image.
    async fn create_instance(
        &mut self,
        entry: &Entry,
        client: &google::Client,
        image: google::Image,
        append: &mut impl AsyncFnMut(&Provision) -> Result<Offset>,
        report: &mut impl FnMut(Event),
    ) -> Result<Result<(), String>> {
        let resource = &entry.resource;
        let Some(declared) = entry.declared.as_ref() else {
            return Ok(Err(String::from("an instance is created only as declared")));
        };
        let Some(host) = declared.host.clone() else {
            return Ok(Err(String::from(
                "an instance is created only as a host declares it",
            )));
        };
        let Some(instance) = self.declaration.google(&host) else {
            return Ok(Err(format!("host `{host}` declares no instance")));
        };
        let address = instance.hostname.as_ref().and_then(|_| {
            self.assigned
                .iter()
                .find(|(address, _)| {
                    matches!(&address.kind, Kind::Google(google::Kind::Address { name, .. })
                        if *name == instance_name(resource))
                })
                .map(|(_, address)| address.clone())
        });
        if instance.hostname.is_some() && address.is_none() {
            self.delete_image(client, &image).await;
            return Ok(Err(String::from("its address was not reserved")));
        }
        let name = instance_name(resource);
        let created = call(
            resource,
            Action::Create,
            append,
            async |request_id: String| {
                client
                    .create_instance(&name, instance, &image, address.as_deref(), &request_id)
                    .await
            },
        )
        .await?;
        if self.delete_image(client, &image).await {
            report(Event::Note(format!("deleted the image {}", image.0)));
        }
        Ok(created.map(|id| {
            self.passed.created.insert(host);
            report(Event::Line(resource.clone(), "created", id));
        }))
    }

    /// Deletes `image`, and holds it among what the pass left when that fails. Returns whether
    /// it was deleted.
    async fn delete_image(&mut self, client: &google::Client, image: &google::Image) -> bool {
        match client.delete_image(image).await {
            Ok(_) => true,
            Err(failure) => {
                let left = format!("the image {}: {}", image.0, failure.message());
                self.passed.left.push(left);
                false
            }
        }
    }

    /// Returns `fields` with each value known: a declared value, or the address its address
    /// holds.
    fn resolve<'v>(
        &self,
        fields: impl IntoIterator<Item = (&'v String, &'v Value)>,
    ) -> Result<Fields<Json>, String> {
        fields
            .into_iter()
            .map(|(field, value)| {
                let value = match value {
                    Value::Known(value) => value.clone(),
                    Value::Assigned(address) => self
                        .assigned
                        .get(address)
                        .cloned()
                        .map(Json::from)
                        .ok_or_else(|| format!("{address} holds no address"))?,
                };
                Ok((field.clone(), value))
            })
            .collect()
    }
}

/// Returns the instance's name of an instance `resource`.
fn instance_name(resource: &Resource) -> String {
    match &resource.kind {
        Kind::Google(
            google::Kind::Instance { name }
            | google::Kind::Address { name, .. }
            | google::Kind::Firewall { name },
        ) => name.clone(),
        _ => String::new(),
    }
}

/// Returns the held value of `field` of `entry`'s resource, or its declared one.
fn held_field(entry: &Entry, field: &str) -> String {
    let held = entry
        .held
        .as_ref()
        .and_then(|held| held.fields.get(field))
        .map(text);
    held.or_else(|| {
        let declared = entry.declared.as_ref()?.fields.get(field)?;
        Some(declared.to_string())
    })
    .unwrap_or_default()
}

/// Makes one change of `resource`: appends its `Provision` with `action` and no outcome, makes
/// `call` with the request id derived from the record's offset, and appends the outcome. Returns
/// the provider's id, or the failure's message.
async fn call(
    resource: &Resource,
    action: Action,
    append: &mut impl AsyncFnMut(&Provision) -> Result<Offset>,
    call: impl AsyncFnOnce(String) -> Call<String>,
) -> Result<Result<String, String>> {
    let mut provision = Provision {
        resource: resource.clone(),
        action,
        outcome: None,
    };
    let offset = append(&provision).await?;
    let request_id = google::request_id(offset, &resource.to_string());
    let outcome = match call(request_id).await {
        Ok(id) => Outcome::Done(id),
        Err(failure) => failure.outcome(),
    };
    provision.outcome = Some(outcome.clone());
    append(&provision).await?;
    Ok(match outcome {
        Outcome::Done(id) => Ok(id),
        Outcome::Refused(message) => Err(format!("refused: {message}")),
        Outcome::Unknown(message) => Err(format!("unknown: {message}")),
    })
}

#[cfg(test)]
mod tests;
