//! [`Accounts`]: the declared accounts with their tokens opened, which read what each account
//! holds and make the plan's changes in one pass.
//!
//! The pass first records what needs no call: confirmations, imports, deletions already done at
//! the provider, and orphanings. Then it runs the steps in order:
//!
//! | # | Step |
//! |---|---|
//! | 1 | addresses: create |
//! | 2 | instances: delete, then create, replace and update |
//! | 3 | firewall rules: create |
//! | 4 | DNS records: create and update |
//! | 5 | DNS records: delete |
//! | 6 | firewall rules: delete |
//! | 7 | addresses: delete |
//!
//! so a record stands only over an address that stands, and one host's seed runs on one machine.
//! Each change appends its `Provision`, makes the call, and appends the outcome. The first change
//! that fails stops the pass.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use identity::{Name, Root, Sealed, Seed};
use log::Offset;
use secrecy::SecretString;

use crate::declaration::{Declaration, File};
use crate::error::{Error, Result};
use crate::http::{Call, Failure};
use crate::plan::{Change, Entry, Held, Value, step};
use crate::record::{Action, Kind, Outcome, Provider, Provision, Resource};
use crate::{cloudflare, google};

/// How long an account has to answer its listing.
const READ: Duration = Duration::from_secs(60);

/// One account's client.
#[derive(Debug, Clone)]
enum Client {
    /// A Google project's.
    Google(google::Client),
    /// A Cloudflare account's.
    Cloudflare(cloudflare::Client),
}

/// The declared accounts, each with its token opened, or why it could not be.
#[derive(Debug)]
pub struct Accounts {
    clients: BTreeMap<(Provider, Name), Result<Client, String>>,
}

/// The answer to the removal question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// Delete each removed resource at its provider.
    Delete,
    /// Leave each at its provider and end the cluster's ownership.
    Orphan,
}

/// The answers a person gave to the plan's questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answers {
    /// The removal question's.
    pub removal: Removal,
    /// The pending creates' question's.
    pub settle: Settle,
}

/// The answer to the question a pending create asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    /// Create each declared resource again.
    Create,
    /// End each pending create, which the next plan decides afresh.
    Forget,
}

/// What the pass reports as it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A resource's line: its word, `created`, `updated`, `deleted`, `orphaned`, `imported`,
    /// `confirmed` or `failed`, and its detail.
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
    /// Opens each account's token under `root`. An account whose token is missing, fails to open
    /// or fails to read as its provider's credential is held with why, and its step fails.
    #[must_use]
    pub fn open(&self, root: &Seed<Root>) -> Accounts {
        let clients = self
            .accounts
            .iter()
            .map(|(key, account)| {
                let opened = || -> Result<Client> {
                    let path = &account.path;
                    let sealed = account.token.as_ref().ok_or_else(|| {
                        Error::declared(format!(
                            "expected the token {path}, found none; seal it with `belmont secret \
                             {path}`"
                        ))
                    })?;
                    let sealed =
                        Sealed::try_from(sealed.as_slice()).map_err(|source| Error::Sealed {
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
                    Ok(match &account.file {
                        File::Google(file) => {
                            let key =
                                gcp_auth::CustomServiceAccount::from_json(text).map_err(|_| {
                                    Error::Token {
                                        path: path.clone(),
                                        message: String::from(
                                            "expected a service account's key as JSON",
                                        ),
                                    }
                                })?;
                            Client::Google(google::Client::new(file, Arc::new(key), mark))
                        }
                        File::Cloudflare(file) => {
                            let token = SecretString::from(text.trim().to_owned());
                            Client::Cloudflare(cloudflare::Client::new(file, token, mark))
                        }
                    })
                };
                (key.clone(), opened().map_err(|error| error.to_string()))
            })
            .collect();
        Accounts { clients }
    }
}

impl Accounts {
    /// Lists what each account holds, the accounts at once, each within its bound.
    pub async fn read(&self) -> Held {
        let reads = self.clients.iter().map(|(key, client)| async move {
            let read = async {
                let listed = match client {
                    Err(message) => return Err(message.clone()),
                    Ok(Client::Google(client)) => client.read().await,
                    Ok(Client::Cloudflare(client)) => client.read().await,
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

    /// Makes the changes of `plan`, a plan of `declaration`, with `answers` to its removals and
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
        let Answers { removal, settle } = answers;
        for entry in plan {
            let recorded = match (&entry.change, removal, settle) {
                (Change::Confirm { id, .. }, ..) => Some((Action::Create, Some(id), "confirmed")),
                (Change::Import { id }, ..) => Some((Action::Import, Some(id), "imported")),
                (Change::Forget { id }, ..) if !is_record(entry) => {
                    Some((Action::Delete, Some(id), "deleted"))
                }
                (Change::Remove { id: None, .. }, ..)
                | (Change::Remove { .. }, Removal::Orphan, _) => {
                    Some((Action::Orphan, None, "orphaned"))
                }
                (Change::Pending { .. }, _, Settle::Forget) => {
                    Some((Action::Orphan, None, "forgotten"))
                }
                (Change::Pending { .. }, _, Settle::Create) if entry.declared.is_none() => {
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
            images,
            assigned: assigned(plan),
            passed: Passed::default(),
        };
        let phases: Vec<(usize, &Entry)> = plan
            .iter()
            .filter_map(|entry| Some((phase(entry, removal, settle)?, entry)))
            .collect();
        for (index, name) in STEPS.iter().enumerate() {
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
                    let rest: Vec<&str> = rest.into_iter().map(|phase| STEPS[phase]).collect();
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

/// Returns whether `entry`'s resource is a DNS record.
fn is_record(entry: &Entry) -> bool {
    matches!(entry.resource.kind, Kind::Cloudflare(_))
}

/// The steps of the pass, in order.
const STEPS: [&str; 7] = [
    "google address",
    "google instance",
    "google firewall",
    "cloudflare dns_record",
    "cloudflare dns_record deletion",
    "google firewall deletion",
    "google address deletion",
];

/// Returns the step of [`STEPS`] in which `entry`'s change calls its provider, with `removal`
/// and `settle` answering its questions, or `None` when it calls none.
fn phase(entry: &Entry, removal: Removal, settle: Settle) -> Option<usize> {
    let deletes = match entry.change {
        Change::Failed(_) if entry.declared.is_none() => true,
        Change::Create { .. } | Change::Replace(_) | Change::Update(_) | Change::Failed(_) => false,
        Change::Pending { .. } if settle == Settle::Create && entry.declared.is_some() => false,
        Change::Remove { id: Some(_), .. } if removal == Removal::Delete => true,
        Change::Forget { .. } if is_record(entry) => true,
        _ => return None,
    };
    Some(match (step(&entry.resource.kind), deletes) {
        (1, _) => 1,
        (position, false) => usize::from(position).min(3),
        (3, true) => 4,
        (2, true) => 5,
        (_, true) => 6,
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
            Some((
                entry.resource.clone(),
                held.fields.get(google::ADDRESS)?.clone(),
            ))
        })
        .collect()
}

/// A pass under way: what it makes changes with, and what it has made.
struct Pass<'a> {
    accounts: &'a Accounts,
    declaration: &'a Declaration,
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
        let client = match self.accounts.client(resource) {
            Ok(client) => client,
            Err(failure) => return Ok(Err(failure.message().to_owned())),
        };
        match (&entry.change, client) {
            (Change::Failed(message), _) => Ok(Err(message.clone())),
            (Change::Create { .. } | Change::Pending { .. }, client) => {
                self.create(entry, client, append, report).await
            }
            (Change::Replace(_), Client::Google(client)) => {
                let Some(image) = self.stage(entry, client, report).await else {
                    return Ok(Err(String::from("staging the image failed")));
                };
                let zone = held_field(entry, "zone");
                let name = instance_name(resource);
                let deleted = call(
                    resource,
                    Action::Delete,
                    append,
                    async |request_id: String| {
                        client.delete_instance(&zone, &name, &request_id).await
                    },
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
                self.create_instance(entry, client, image, append, report)
                    .await
            }
            (Change::Update(differences), client) => {
                let value = |field: &str| {
                    differences
                        .iter()
                        .find(|difference| difference.field == field)
                        .map(|difference| difference.declared.to_string())
                };
                let updated = match (client, &resource.kind) {
                    (Client::Google(client), Kind::Google(google::Kind::Instance { name })) => {
                        let zone = held_field(entry, "zone");
                        let machine_type = entry
                            .declared
                            .as_ref()
                            .and_then(|declared| self.declaration.google(&declared.host))
                            .map(|instance| instance.machine_type.clone())
                            .or_else(|| value("machine-type"))
                            .unwrap_or_default();
                        call(
                            resource,
                            Action::Update,
                            append,
                            async |request_id: String| {
                                client
                                    .set_machine_type(&zone, name, &machine_type, &request_id)
                                    .await
                            },
                        )
                        .await?
                    }
                    (
                        Client::Cloudflare(client),
                        Kind::Cloudflare(cloudflare::Kind::DnsRecord { zone, .. }),
                    ) => {
                        let content = match self.content(entry) {
                            Ok(content) => content,
                            Err(message) => return Ok(Err(message)),
                        };
                        let record = entry
                            .held
                            .as_ref()
                            .map(|held| held.id.clone())
                            .unwrap_or_default();
                        call(resource, Action::Update, append, async |_: String| {
                            client.update(zone, &record, &content).await
                        })
                        .await?
                    }
                    _ => Err(String::from("its kind holds no field to update")),
                };
                if updated.is_ok()
                    && let (Kind::Google(google::Kind::Instance { .. }), Some(declared)) =
                        (&resource.kind, &entry.declared)
                {
                    self.passed.restarted.insert(declared.host.clone());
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
            (Change::Forget { id }, Client::Cloudflare(client)) => {
                let Kind::Cloudflare(cloudflare::Kind::DnsRecord { zone, .. }) = &resource.kind
                else {
                    return Ok(Err(String::from("its kind is not its account's")));
                };
                match client.get(zone, id).await {
                    Ok(false) => {
                        let provision = Provision {
                            resource: resource.clone(),
                            action: Action::Delete,
                            outcome: Some(Outcome::Done(id.clone())),
                        };
                        append(&provision).await?;
                        report(Event::Line(
                            resource.clone(),
                            "deleted",
                            String::from("already gone"),
                        ));
                        Ok(Ok(()))
                    }
                    Ok(true) => {
                        let deleted = call(resource, Action::Delete, append, async |_: String| {
                            client.delete(zone, id).await
                        })
                        .await?;
                        Ok(deleted.map(|_| {
                            report(Event::Line(resource.clone(), "deleted", String::new()))
                        }))
                    }
                    Err(failure) => Ok(Err(format!(
                        "it is not listed, and reading it by its id failed: {}",
                        failure.message()
                    ))),
                }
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
                    (
                        Client::Cloudflare(client),
                        Kind::Cloudflare(cloudflare::Kind::DnsRecord { zone, .. }),
                    ) => {
                        call(resource, Action::Delete, append, async |_: String| {
                            client.delete(zone, &id).await
                        })
                        .await?
                    }
                    _ => Err(String::from("its kind is not its account's")),
                };
                Ok(
                    deleted
                        .map(|_| report(Event::Line(resource.clone(), "deleted", String::new()))),
                )
            }
            _ => Ok(Ok(())),
        }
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
            (
                Client::Cloudflare(client),
                Kind::Cloudflare(cloudflare::Kind::DnsRecord { zone, r#type, name }),
            ) => {
                let content = match self.content(entry) {
                    Ok(content) => content,
                    Err(message) => return Ok(Err(message)),
                };
                let created = call(resource, Action::Create, append, async |_: String| {
                    client.create(zone, r#type, name, &content).await
                })
                .await?;
                return Ok(
                    created.map(|_| report(Event::Line(resource.clone(), "created", content)))
                );
            }
            _ => Err(String::from("its kind is not its account's")),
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
        let declared = entry.declared.as_ref()?;
        let host = &declared.host;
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
        let host = declared.host.clone();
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

    /// Returns the content of `entry`'s record: the declared value, or the address its address
    /// holds.
    fn content(&self, entry: &Entry) -> Result<String, String> {
        let declared = entry
            .declared
            .as_ref()
            .and_then(|declared| declared.fields.get(cloudflare::CONTENT));
        match declared {
            Some(Value::Known(content)) => Ok(content.clone()),
            Some(Value::Assigned(address)) => self
                .assigned
                .get(address)
                .cloned()
                .ok_or_else(|| format!("{address} holds no address")),
            None => Err(String::from("a record is created only as declared")),
        }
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
        Kind::Cloudflare(_) => String::new(),
    }
}

/// Returns the held value of `field` of `entry`'s resource, or its declared one.
fn held_field(entry: &Entry, field: &str) -> String {
    let held = entry
        .held
        .as_ref()
        .and_then(|held| held.fields.get(field))
        .cloned();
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
