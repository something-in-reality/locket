//! [`Accounts`]: the declared accounts with their clients, which read what each account holds
//! and make the plan's changes in one pass.
//!
//! The pass plans again first, and makes only a change that is the one the owner was shown: a
//! resource whose entry differs is left alone and said to have changed since the plan. It makes
//! each account's changes on their own: one step for each kind in the order of
//! [`Step`](crate::kind::Step), creating, updating and replacing, then one for each kind in
//! reverse, deleting and archiving. Each change is one or more calls through the account's
//! [`DynProvider`] within its kind's limit, whose answer is compared
//! with what was held and sent: a field the provider accepted and did not set, a field not sent
//! that no longer holds its value, or an object created under a name its declaration does not
//! find, fails the change. A removal the provider answers absent is done once a read of its
//! account no longer finds it, and one whose object the new plan no longer finds is done. A
//! change that fails stops its account, and a
//! kind whose plan holds a failure makes no change in its account; the other accounts and kinds
//! go on, and the next plan reads what the accounts then hold. A pending change, whose value a
//! change of the same pass makes, as a record of an address not yet reserved, is made in a second
//! round: the pass plans again after the first, and makes each pending change now known that
//! follows what the plan showed of it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Bound::{Excluded, Unbounded};
use std::time::Duration;

use futures_util::future::join_all;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::Value as Json;

use crate::declared::{Declared, File, Owner};
use crate::error::{Error, Result};
use crate::google_cloud::{self, Images};
use crate::http::{Call, Failure};
use crate::kind::{LIMIT, Phase, Removal, Step};
use crate::plan::{Change, Entry, Fields, Held, Listed, Plan, differences, shown, text};
use crate::provider::DynProvider;
use crate::resource::{Provider, Resource};
use crate::{cloudflare, resend};

/// Returns what `call`, an account's read or one change, returns within `limit`, or the failure
/// of a call whose outcome is unknown.
async fn bounded<T>(limit: Duration, call: impl Future<Output = Call<T>>) -> Call<T> {
    tokio::time::timeout(limit, call).await.unwrap_or_else(|_| {
        Err(Failure::Unknown(format!(
            "timed out after {}",
            jiff::fmt::friendly::SpanPrinter::new().unsigned_duration_to_string(&limit)
        )))
    })
}

/// What the pass did with one resource, as it reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Made: `created` or `updated` with the fields it set, or removed, `deleted` or as its
    /// kind's archiving (`archived`, `suspended`), with the provider's id of it.
    Made(&'static str, String),
    /// Left as held, with why.
    Left(String),
    /// Found absent, its removal already made, with what says so.
    Absent(String),
    /// Failed, with why.
    Failed(Failure),
}

impl fmt::Display for Outcome {
    /// Writes its word, then its detail: `created <fields>`, `left <why>`, `absent <why>`,
    /// `failed <failure>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Made(word, detail) => write!(f, "{word} {detail}"),
            Outcome::Left(why) => write!(f, "left {why}"),
            Outcome::Absent(why) => write!(f, "absent {why}"),
            Outcome::Failed(failure) => write!(f, "failed {failure}"),
        }
    }
}

/// The clients of one provider's accounts, by account, or why its token failed.
type Clients<'a> = Call<BTreeMap<String, Box<dyn DynProvider + 'a>>>;

/// The declared accounts, each provider's with its token opened, or why it could not be, and the
/// declaration they hold.
#[derive(Debug)]
pub struct Accounts<'a> {
    clients: BTreeMap<Provider, Clients<'a>>,
    declaration: Declared,
}

impl Declared {
    /// Opens each account's client with its provider's token, which `token` returns opened, once
    /// per provider, or says why it fails to open; a Google Cloud project's with `images`, the
    /// source of its hosts' boot disks, when given. A provider whose token fails, or fails to read
    /// as its credential, is held with why, and none of its accounts is read; so is Google Cloud
    /// before [`Declared::with_hosts`].
    #[must_use]
    pub fn open<'a, E: std::error::Error>(
        &self,
        mut token: impl FnMut(Provider) -> Result<SecretString, E>,
        images: Option<&'a dyn Images>,
    ) -> Accounts<'a> {
        let providers: BTreeSet<Provider> = self
            .accounts
            .keys()
            .map(|(provider, _)| *provider)
            .collect();
        let clients = providers
            .into_iter()
            .map(|provider| {
                let token = (provider != Provider::Resend)
                    .then(|| token(provider).map_err(|error| refused(&error)));
                let opened = self
                    .accounts
                    .iter()
                    .filter(|((of, _), _)| *of == provider)
                    .map(|((_, account), file)| {
                        let owner = &self.owner;
                        let token = token.as_ref().map(Result::as_ref);
                        let client = client(file, account, owner, token, images)?;
                        Ok((account.clone(), client))
                    })
                    .collect();
                (provider, opened)
            })
            .collect();
        Accounts {
            clients,
            declaration: self.clone(),
        }
    }
}

/// Returns the client of `account`, declared as `file`, with its provider's `token`, or why the
/// token failed, a zone's reading the records `owner` marks, a Resend domain's with its own key,
/// and for a Google Cloud project `images`, as its locket's. A Google Cloud project whose locket and hosts
/// [`Declared::with_hosts`] has not given is not read, whatever its token; nor is a zone of a
/// locket whose hosts did not evaluate.
fn client<'a>(
    file: &File,
    account: &str,
    owner: &Owner,
    token: Option<Result<&SecretString, &Failure>>,
    images: Option<&'a dyn Images>,
) -> Call<Box<dyn DynProvider + 'a>> {
    let unread = || {
        let unread = "not read: its resources derive from the locket's hosts";
        Failure::Refused(String::from(unread))
    };
    match (file, owner) {
        (File::GoogleCloud(google_cloud::Project { locket: None, .. }), _) => return Err(unread()),
        (File::Cloudflare(cloudflare::Directory::Zone(_)), Owner::Unevaluated) => {
            let unread = "not read: the locket's hosts, whose records it holds, did not evaluate";
            return Err(Failure::Refused(String::from(unread)));
        }
        _ => {}
    }
    let owner = match owner {
        Owner::Locket(id) => Some(id.as_str()),
        Owner::Absent | Owner::Unevaluated => None,
    };
    if let File::Resend(domain) = file {
        return Ok(Box::new(resend::Client::new(account, domain.key.0.clone())));
    }
    let token = token.expect("a provider's token opens for each of its accounts but Resend's");
    let text = token.map_err(Clone::clone)?.expose_secret();
    let bearer = || SecretString::from(text.trim().to_owned());
    Ok(match file {
        File::Cloudflare(directory) => directory.client(account, bearer(), owner),
        File::Forge(owner) => owner.client(account, bearer()),
        File::Resend(_) => unreachable!("a Resend domain's client takes its own key"),
        File::GoogleCloud(google_cloud::Project {
            locket,
            buckets,
            number,
            ..
        }) => {
            let (locket, _) = locket.clone().ok_or_else(unread)?;
            let client = google_cloud::Client::new(account, locket, text, images)?;
            Box::new(client.with_buckets(buckets.clone(), *number))
        }
    })
}

/// Returns the refusal of a provider whose token fails: `error` and each of its sources.
pub(crate) fn refused(error: &dyn std::error::Error) -> Failure {
    let chain = std::iter::successors(Some(error), |error| error.source());
    Failure::Refused(
        chain
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": "),
    )
}

impl<'a> Accounts<'a> {
    /// Returns the declaration the accounts are held to.
    #[must_use]
    pub fn declared(&self) -> &Declared {
        &self.declaration
    }

    /// Returns each declared account, by its provider and name.
    pub fn accounts(&self) -> impl Iterator<Item = (Provider, &str)> {
        let accounts = self.declaration.accounts.keys();
        accounts.map(|(provider, account)| (*provider, account.as_str()))
    }

    /// Lists what each account holds, every account of every provider at once, each within its
    /// bound: the kinds its provider creates on request and those it declares. `reading` returns
    /// what is held while an account is read, which is dropped once it is.
    pub(crate) async fn read<R>(&self, reading: impl Fn(Provider, &str) -> R) -> Held {
        let reading = &reading;
        let providers = self.clients.iter().map(|(provider, clients)| async move {
            let held = match clients {
                Ok(clients) => {
                    let reads = clients.iter().map(|(account, client)| async move {
                        let _reading = reading(*provider, account);
                        let scope = self.declaration.scope(*provider, account);
                        let read = bounded(LIMIT, client.read(&scope)).await;
                        (account.clone(), read)
                    });
                    Ok(join_all(reads).await.into_iter().collect())
                }
                Err(failure) => Err(failure.clone()),
            };
            (*provider, held)
        });
        join_all(providers).await.into_iter().collect()
    }

    /// Reads each account and returns the plan of the declaration against what it holds.
    pub async fn plan(&self) -> Plan {
        self.plan_with(|_, _| ()).await
    }

    /// Plans as [`Accounts::plan`] does, `reading` returning what is held while an account is
    /// read.
    pub async fn plan_with<R>(&self, reading: impl Fn(Provider, &str) -> R) -> Plan {
        self.declaration.plan(&self.read(reading).await)
    }

    /// Plans again, and makes the changes of `diff` that the new plan holds the same, account
    /// by account; `reading` returns what is held while an account is read, and `making` what is
    /// held while a change is made, each dropped once it is. Then, when `diff` holds a pending
    /// change, plans a second time and makes each that is now known and follows what `diff`
    /// showed of it: a creation of its fields, or an update of what it held. Reports each change
    /// as its resource and its [`Outcome`]; a resource whose entry changed since `diff` is left
    /// alone and reported left with its new entry, and a removal whose object the new plan no
    /// longer holds is reported absent `already`.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`] naming each account unread, each kind of an account whose plan holds a
    /// failure, which makes no change, each account whose change failed, which stops at that
    /// change's step, each resource that changed since `diff`, and each pending change still
    /// waiting.
    pub async fn pass_with<R, M>(
        &self,
        plan: &Plan,
        reading: impl Fn(Provider, &str) -> R,
        making: impl Fn(&Entry) -> M,
        mut report: impl FnMut(&Resource, Outcome),
    ) -> Result<()> {
        type Phases<'a> = BTreeMap<Phase, Vec<&'a Entry>>;
        let now = self.plan_with(&reading).await;
        let mut stopped: Vec<String> = now
            .unread()
            .iter()
            .map(|(subject, failure)| format!("failed to read {subject}: {}", failure.message()))
            .collect();
        let vanished = plan.entries().iter().filter(|entry| {
            matches!(entry.change, Change::Remove(_))
                && now.entry(&entry.resource).is_none()
                && now.reads(&entry.resource)
        });
        let mut accounts: BTreeMap<(Provider, &str), Phases<'_>> = BTreeMap::new();
        let mut failed: BTreeSet<(Provider, &str)> = BTreeSet::new();
        for entry in now.entries().iter().chain(vanished) {
            let key = (
                entry.resource.kind.provider(),
                entry.resource.account.as_str(),
            );
            let phases = accounts.entry(key).or_default();
            phases.entry(entry.phase()).or_default().push(entry);
        }
        for ((provider, account), phases) in &accounts {
            let blocked: BTreeSet<Step> = phases
                .values()
                .flatten()
                .filter(|entry| matches!(entry.change, Change::Failed(_)))
                .map(|entry| entry.resource.kind.step())
                .collect();
            stopped.extend(
                blocked
                    .iter()
                    .map(|step| format!("{provider}/{account} at {step}: plan failed")),
            );
            'phases: for (phase, entries) in phases {
                for entry in entries {
                    let idle = blocked.contains(&entry.resource.kind.step())
                        || matches!(entry.change, Change::Unchanged | Change::Pending { .. });
                    if idle {
                        continue;
                    }
                    if now.entry(&entry.resource).is_none() {
                        report(&entry.resource, Outcome::Absent(String::from("already")));
                        continue;
                    }
                    if plan.entry(&entry.resource) != Some(*entry) {
                        let now = format!("{} {}", entry.word(), entry.detail());
                        let why = format!("changed since the plan, now {}", now.trim_end());
                        report(&entry.resource, Outcome::Left(why));
                        stopped.push(format!("{} changed since the plan", entry.resource));
                        continue;
                    }
                    if self.make(entry, &making, &mut report).await.is_ok() {
                        continue;
                    }
                    failed.insert((*provider, account));
                    let rest: Vec<String> = phases
                        .range((Excluded(*phase), Unbounded))
                        .map(|(phase, _)| phase.to_string())
                        .collect();
                    stopped.push(if rest.is_empty() {
                        format!("{provider}/{account} failed at {phase}")
                    } else {
                        format!(
                            "{provider}/{account} failed at {phase}, skipped {}",
                            rest.join(", ")
                        )
                    });
                    break 'phases;
                }
            }
        }
        let pending = plan.entries().iter().filter(|entry| {
            let key = (
                entry.resource.kind.provider(),
                entry.resource.account.as_str(),
            );
            matches!(entry.change, Change::Pending { .. })
                && now.entry(&entry.resource) == Some(*entry)
                && !failed.contains(&key)
        });
        let pending: Vec<&Entry> = pending.collect();
        if !pending.is_empty() {
            let known = self.plan_with(&reading).await;
            for shown in pending {
                let resource = &shown.resource;
                match known.entry(resource) {
                    Some(Entry {
                        change: Change::Unchanged,
                        ..
                    }) => {}
                    Some(Entry {
                        change: Change::Pending { awaits, .. },
                        ..
                    }) => {
                        let why = format!("still waits on {awaits}");
                        stopped.push(format!("{resource} {why}"));
                        report(resource, Outcome::Left(why));
                    }
                    Some(entry) if follows(&shown.change, &entry.change) => {
                        if self.make(entry, &making, &mut report).await.is_err() {
                            let (provider, account) = (resource.kind.provider(), &resource.account);
                            let phase = entry.phase();
                            stopped.push(format!("{provider}/{account} failed at {phase}"));
                        }
                    }
                    entry => {
                        let now = entry.map_or_else(
                            || String::from("not planned"),
                            |entry| format!("{} {}", entry.word(), entry.detail()),
                        );
                        let why = format!("changed since the plan, now {}", now.trim_end());
                        report(resource, Outcome::Left(why));
                        stopped.push(format!("{resource} changed since the plan"));
                    }
                }
            }
            // What a pending resource's origin requires beyond what the plan showed, as a
            // Resend domain's tracking record, is left to the next plan, which shows it.
            for entry in known.entries() {
                if plan.entry(&entry.resource).is_none() && entry.change != Change::Unchanged {
                    let resource = &entry.resource;
                    let why = String::from("not in the plan");
                    report(resource, Outcome::Left(why));
                    stopped.push(format!("{resource} not in the plan"));
                }
            }
        }
        if stopped.is_empty() {
            Ok(())
        } else {
            Err(Error::Stopped(stopped))
        }
    }

    /// Makes `entry`'s change within its kind's limit, with what `making` returns held while it
    /// is made, and reports a failure.
    async fn make<M>(
        &self,
        entry: &Entry,
        making: &impl Fn(&Entry) -> M,
        report: &mut impl FnMut(&Resource, Outcome),
    ) -> Call<()> {
        let _making = making(entry);
        let limit = entry.resource.kind.info().limit;
        let made = bounded(limit, self.change(entry, report)).await;
        if let Err(failure) = &made {
            report(&entry.resource, Outcome::Failed(failure.clone()));
        }
        made
    }

    /// Makes `entry`'s change through its account's client, and reports it. A removal, or a
    /// replacement's deletion, that the provider answers absent is done once confirmed, and says
    /// so.
    async fn change(&self, entry: &Entry, report: &mut impl FnMut(&Resource, Outcome)) -> Call<()> {
        let resource = &entry.resource;
        let kind = &resource.kind;
        match &entry.change {
            Change::Failed(failure) => Err(failure.clone()),
            Change::Create(fields) => {
                let created = self.client(resource)?.create(kind, fields).await?;
                applied(resource, fields, None, &created)?;
                report(resource, Outcome::Made("created", shown(fields)));
                Ok(())
            }
            Change::Update { held, differences } => {
                let fields: Fields<Json> = differences
                    .iter()
                    .map(|difference| (difference.field.clone(), difference.declared.clone()))
                    .collect();
                let updated = self.client(resource)?.update(kind, held, &fields).await?;
                applied(resource, &fields, Some(held), &updated)?;
                report(resource, Outcome::Made("updated", shown(&fields)));
                Ok(())
            }
            Change::Replace { held, fields, .. } => {
                self.delete(resource, held, report).await?;
                let created = self.client(resource)?.create(kind, fields).await?;
                applied(resource, fields, None, &created)?;
                report(resource, Outcome::Made("created", shown(fields)));
                Ok(())
            }
            Change::Remove(held) => match entry.removal() {
                Removal::Archive { field, past, .. } => {
                    self.archive(resource, held, (field, past), report).await
                }
                Removal::Delete => self.delete(resource, held, report).await,
            },
            Change::Unchanged | Change::Pending { .. } => Ok(()),
        }
    }

    /// Archives `resource`, held as `held`, by setting its `field` true, and reports it `past`,
    /// or already absent when its provider answers so and a read confirms it.
    async fn archive(
        &self,
        resource: &Resource,
        held: &Listed,
        (field, past): (&str, &'static str),
        report: &mut impl FnMut(&Resource, Outcome),
    ) -> Call<()> {
        let kind = &resource.kind;
        let archived = Fields::from([(String::from(field), Json::Bool(true))]);
        match self.client(resource)?.update(kind, held, &archived).await {
            Ok(updated) => {
                applied(resource, &archived, Some(held), &updated)?;
                report(resource, Outcome::Made(past, held.id.clone()));
                Ok(())
            }
            Err(Failure::Absent(message)) => self.confirm(resource, held, &message, report).await,
            Err(failure) => Err(failure),
        }
    }

    /// Deletes `resource`, held as `held`, and reports it deleted, or already absent when its
    /// provider answers so and a read confirms it.
    async fn delete(
        &self,
        resource: &Resource,
        held: &Listed,
        report: &mut impl FnMut(&Resource, Outcome),
    ) -> Call<()> {
        match self
            .client(resource)?
            .delete(&resource.kind, &held.id)
            .await
        {
            Ok(()) => {
                report(resource, Outcome::Made("deleted", held.id.clone()));
                Ok(())
            }
            Err(Failure::Absent(message)) => self.confirm(resource, held, &message, report).await,
            Err(failure) => Err(failure),
        }
    }

    /// Reads `resource`'s account again after its provider answered a removal of `held` absent
    /// with `message`: when the account no longer holds `held`, reports it absent already;
    /// otherwise fails with the provider's answer, as a provider answers not found for an object
    /// its token may not change.
    async fn confirm(
        &self,
        resource: &Resource,
        held: &Listed,
        message: &str,
        report: &mut impl FnMut(&Resource, Outcome),
    ) -> Call<()> {
        let scope = self
            .declaration
            .scope(resource.kind.provider(), &resource.account);
        let listing = self.client(resource)?.read(&scope).await?;
        if let Some((_, failure)) = listing
            .failed
            .iter()
            .find(|(kind, _)| resource.kind.names(kind))
        {
            return Err(failure.clone());
        }
        let still = listing
            .listed
            .iter()
            .any(|listed| listed.id == held.id && resource.kind.names(&listed.kind));
        if still {
            return Err(Failure::Refused(format!(
                "still held after a not-found answer: {message}"
            )));
        }
        report(resource, Outcome::Absent(format!("already; {message}")));
        Ok(())
    }

    /// Returns the client of `resource`'s account, or why it has none.
    fn client(&self, resource: &Resource) -> Call<&(dyn DynProvider + 'a)> {
        let clients = self
            .clients
            .get(&resource.kind.provider())
            .ok_or_else(|| Failure::Refused(String::from("provider not declared")))?;
        let clients = clients.as_ref().map_err(Clone::clone)?;
        clients
            .get(&resource.account)
            .map(AsRef::as_ref)
            .ok_or_else(|| Failure::Refused(String::from("account not declared")))
    }
}

/// Returns whether `known`, a change planned once its value is known, follows `pending`, the
/// change `diff` showed waiting on it: a creation, where nothing was held, of every field shown,
/// or an update of the object held then, setting none of the fields shown to another value.
fn follows(pending: &Change, known: &Change) -> bool {
    let Change::Pending { held, fields, .. } = pending else {
        return false;
    };
    match (held, known) {
        (None, Change::Create(created)) => fields
            .iter()
            .all(|(field, value)| created.get(field) == Some(value)),
        (
            Some(held),
            Change::Update {
                held: now,
                differences,
            },
        ) => {
            held.id == now.id
                && differences.iter().all(|difference| {
                    fields
                        .get(&difference.field)
                        .is_none_or(|value| *value == difference.declared)
                })
        }
        _ => false,
    }
}

/// Returns the failure of a change of `resource`, held as `before` when it existed, whose
/// provider accepted `sent` and now holds `held`: when `held` is under a name `resource` does
/// not find, which the next plan would create again; when a field of `sent` the provider sets
/// before its call returns does not agree with what `held` holds; or when a field `before` holds
/// and `sent` leaves out no longer agrees with its value, each as the kind compares them.
fn applied(
    resource: &Resource,
    sent: &Fields<Json>,
    before: Option<&Listed>,
    held: &Listed,
) -> Call<()> {
    let kind = &resource.kind;
    if !kind.names(&held.kind) {
        let named = Resource {
            account: resource.account.clone(),
            kind: held.kind.clone(),
        };
        return Err(Failure::Kept(format!(
            "{} holds it as {named}, not under its declared name",
            kind.provider()
        )));
    }
    let info = kind.info();
    let settled: Fields<Json> = sent
        .iter()
        .filter(|(field, _)| !info.is_asynchronous(field))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect();
    let kept = differences(kind, &held.fields, &settled);
    let unsent: Fields<Json> = before
        .into_iter()
        .flat_map(|before| &before.fields)
        .filter(|(field, _)| !sent.contains_key(*field))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect();
    let changed = differences(kind, &held.fields, &unsent);
    let mut failures = Vec::new();
    if !kept.is_empty() {
        failures.push(format!(
            "{} accepted the change and kept {}",
            kind.provider(),
            shown(
                kept.iter()
                    .map(|difference| (&difference.field, &difference.held))
            )
        ));
    }
    if !changed.is_empty() {
        let changed: Vec<String> = changed
            .iter()
            .map(|difference| {
                format!(
                    "{}: {} -> {}",
                    difference.field,
                    text(&difference.declared),
                    text(&difference.held)
                )
            })
            .collect();
        failures.push(format!(
            "{} changed a field not sent: {}",
            kind.provider(),
            changed.join(", ")
        ));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(Failure::Kept(failures.join("; ")))
    }
}

#[cfg(test)]
mod tests;
