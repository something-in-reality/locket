//! [`Accounts`]: the declared accounts with their clients, which read what each account holds
//! and make the plan's changes in one pass.
//!
//! The pass plans again first, and makes only a change that is the one the owner was shown: a
//! resource whose entry differs is left alone and said to have changed since the plan. It makes
//! each account's changes on their own: one step for each kind in the order of
//! [`Step`](crate::kind::Step), creating, updating and replacing, then one for each kind in
//! reverse, deleting and archiving, each replacement, asked create, asked update and removal only
//! once agreed to; a resource whose question is not agreed to is left as held. Each change is one
//! or more calls through the account's [`DynProvider`] within its kind's limit, whose answer is compared
//! with what was held and sent: a field the provider accepted and did not set, a field not sent
//! that no longer holds its value, or an object created under a name its declaration does not
//! find, fails the change. A removal the provider answers absent is done once a read of its
//! account no longer finds it, and one whose object the new plan no longer finds is done. A
//! change that fails stops its account, and a
//! kind whose plan holds a failure makes no change in its account; the other accounts and kinds
//! go on, and the next plan reads what the accounts then hold.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Bound::{Excluded, Unbounded};
use std::time::Duration;

use futures_util::future::join_all;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::Value as Json;

use crate::declaration::{Declaration, File};
use crate::error::{Error, Result};
use crate::google_cloud::{self, Images};
use crate::http::{Call, Failure, Pace};
use crate::kind::{LIMIT, Phase, Removal, Step};
use crate::plan::{Change, Entry, Fields, Held, Listed, Plan, differences, joined, shown, text};
use crate::provider::DynProvider;
use crate::resource::{Provider, Resource};
use crate::{github, google_workspace, resend};

/// Returns what `call`, an account's read or one change, returns within `limit`, or the failure
/// of a call whose outcome is unknown.
async fn bounded<T>(limit: Duration, call: impl Future<Output = Call<T>>) -> Call<T> {
    tokio::time::timeout(limit, call).await.unwrap_or_else(|_| {
        Err(Failure::Unknown(format!(
            "timed out after {}; plan again to read what the provider holds",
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
    declaration: Declaration,
}

impl Declaration {
    /// Opens each account's client with its provider's token, which `token` returns opened, once
    /// per provider, or says why it fails to open, and the token's [`Pace`], shared by the
    /// provider's accounts; a Google Cloud project's with `images`, the source of its hosts' boot
    /// disks. A provider whose token fails, or fails to read as its credential, is held with why,
    /// and none of its accounts is read; so is Google Cloud before
    /// [`Declaration::with_hosts`].
    #[must_use]
    pub fn open<'a, E: std::error::Error>(
        &self,
        mut token: impl FnMut(Provider) -> Result<SecretString, E>,
        images: &'a dyn Images,
    ) -> Accounts<'a> {
        let providers: BTreeSet<Provider> = self
            .accounts
            .keys()
            .map(|(provider, _)| *provider)
            .collect();
        let clients = providers
            .into_iter()
            .map(|provider| {
                if provider == Provider::GoogleCloud && !self.hosts {
                    let unread = "not read: its resources derive from the cluster's hosts";
                    return (provider, Err(Failure::Refused(String::from(unread))));
                }
                let pace = Pace::new(provider.write_gap());
                let opened = token(provider)
                    .map_err(|error| refused(&error))
                    .and_then(|token| {
                        self.accounts
                            .iter()
                            .filter(|((of, _), _)| *of == provider)
                            .map(|((_, account), file)| {
                                let client = client(file, account, &token, &pace, images)?;
                                Ok((account.clone(), client))
                            })
                            .collect()
                    });
                (provider, opened)
            })
            .collect();
        Accounts {
            clients,
            declaration: self.clone(),
        }
    }
}

/// Returns the client of `account`, declared as `file`, with its provider's `token` and the
/// token's `pace`, and for a Google Cloud project `images`.
fn client<'a>(
    file: &File,
    account: &str,
    token: &SecretString,
    pace: &Pace,
    images: &'a dyn Images,
) -> Call<Box<dyn DynProvider + 'a>> {
    let text = token.expose_secret();
    let bearer = || SecretString::from(text.trim().to_owned());
    Ok(match file {
        File::Cloudflare(directory) => directory.client(account, bearer()),
        File::Github(_) => Box::new(github::Client::new(account, bearer(), pace.clone())),
        File::Resend(_) => Box::new(resend::Client::new(account, bearer())),
        File::GoogleWorkspace(file) => Box::new(
            google_workspace::Client::new(account, file, text).map_err(|error| refused(&error))?,
        ),
        File::GoogleCloud(_) => Box::new(
            google_cloud::Client::new(account, text, images).map_err(|error| refused(&error))?,
        ),
    })
}

/// Returns the refusal of a provider whose token fails: `error` and each of its sources.
fn refused(error: &dyn std::error::Error) -> Failure {
    let chain = std::iter::successors(Some(error), |error| error.source());
    Failure::Refused(
        chain
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": "),
    )
}

impl<'a> Accounts<'a> {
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
        Plan::new(&self.declaration.resources, &self.read(reading).await)
    }

    /// Plans again, and makes the changes of `plan` that the new plan holds the same, account
    /// by account, each replacement, asked update and removal only when `agreed` names its
    /// resource. Reports each change as its resource and its [`Outcome`]; a resource whose entry
    /// changed since `plan` is left alone and reported left with its new entry, and an agreed
    /// removal whose object the new plan no longer holds is reported absent `already`.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`] naming each account unread, each kind of an account whose plan holds a
    /// failure, which makes no change, each account whose change failed, which stops at that
    /// change's step, and each resource that changed since `plan`.
    pub async fn pass(
        &self,
        plan: &Plan,
        agreed: &BTreeSet<Resource>,
        report: impl FnMut(&Resource, Outcome),
    ) -> Result<()> {
        self.pass_with(plan, agreed, |_, _| (), |_| (), report)
            .await
    }

    /// Passes as [`Accounts::pass`] does, `reading` returning what is held while an account is
    /// read, and `making` what is held while a change is made, each dropped once it is.
    ///
    /// # Errors
    ///
    /// Those of [`Accounts::pass`].
    pub async fn pass_with<R, M>(
        &self,
        plan: &Plan,
        agreed: &BTreeSet<Resource>,
        reading: impl Fn(Provider, &str) -> R,
        making: impl Fn(&Entry) -> M,
        mut report: impl FnMut(&Resource, Outcome),
    ) -> Result<()> {
        type Phases<'a> = BTreeMap<Phase, Vec<&'a Entry>>;
        let now = self.plan_with(reading).await;
        let mut stopped: Vec<String> = now
            .unread()
            .iter()
            .map(|(subject, failure)| format!("failed to read {subject}: {}", failure.message()))
            .collect();
        let vanished = plan.entries().iter().filter(|entry| {
            matches!(entry.change, Change::Undeclared(_))
                && agreed.contains(&entry.resource)
                && now.entry(&entry.resource).is_none()
                && now.reads(&entry.resource)
        });
        let mut accounts: BTreeMap<(Provider, &str), Phases<'_>> = BTreeMap::new();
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
                    let agreed = agreed.contains(&entry.resource);
                    let idle = blocked.contains(&entry.resource.kind.step())
                        || match entry.change {
                            Change::Unchanged => true,
                            Change::Undeclared(_) => !agreed,
                            _ => false,
                        };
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
                    let _making = making(entry);
                    let limit = entry.resource.kind.info().limit;
                    let made = bounded(limit, self.change(entry, agreed, &mut report)).await;
                    let Err(failure) = made else {
                        continue;
                    };
                    report(&entry.resource, Outcome::Failed(failure.clone()));
                    let rest: Vec<String> = phases
                        .range((Excluded(*phase), Unbounded))
                        .map(|(phase, _)| phase.to_string())
                        .collect();
                    stopped.push(if rest.is_empty() {
                        format!("{provider}/{account} failed at {phase}")
                    } else {
                        format!(
                            "{provider}/{account} failed at {phase}; {} not run",
                            rest.join(", ")
                        )
                    });
                    break 'phases;
                }
            }
        }
        if stopped.is_empty() {
            Ok(())
        } else {
            Err(Error::Stopped(stopped))
        }
    }

    /// Makes `entry`'s change through its account's client, a replacement, a create or an update
    /// that asks, or a removal only when `agreed`, and reports it. A create not agreed to makes
    /// nothing, and an update or a replacement not agreed to leaves the resource as held, every
    /// field of it; each says so. A removal, or a replacement's deletion, that the provider
    /// answers absent is done once confirmed, and says so.
    async fn change(
        &self,
        entry: &Entry,
        agreed: bool,
        report: &mut impl FnMut(&Resource, Outcome),
    ) -> Call<()> {
        let resource = &entry.resource;
        let kind = &resource.kind;
        match &entry.change {
            Change::Failed(failure) => Err(failure.clone()),
            Change::Create(_) if !agreed && entry.question().is_some() => {
                let why = format!("not created: {}", joined(&entry.asked()));
                report(resource, Outcome::Left(why));
                Ok(())
            }
            Change::Create(fields) => {
                let created = self.client(resource)?.create(kind, fields).await?;
                applied(resource, fields, None, &created)?;
                report(resource, Outcome::Made("created", shown(fields)));
                Ok(())
            }
            Change::Update { differences, .. } | Change::Replace { differences, .. }
                if !agreed && entry.question().is_some() =>
            {
                let why = format!("as held: {}", joined(differences));
                report(resource, Outcome::Left(why));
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
            Change::Undeclared(held) if agreed => match kind.archived() {
                Some(field) => self.archive(resource, held, field, report).await,
                None => self.delete(resource, held, report).await,
            },
            Change::Unchanged | Change::Undeclared(_) => Ok(()),
        }
    }

    /// Archives `resource`, held as `held`, by setting its `field` true, and reports it as its
    /// kind's removal says, or already absent when its provider answers so and a read confirms
    /// it.
    async fn archive(
        &self,
        resource: &Resource,
        held: &Listed,
        field: &str,
        report: &mut impl FnMut(&Resource, Outcome),
    ) -> Call<()> {
        let kind = &resource.kind;
        let archived = Fields::from([(String::from(field), Json::Bool(true))]);
        match self.client(resource)?.update(kind, held, &archived).await {
            Ok(updated) => {
                applied(resource, &archived, Some(held), &updated)?;
                let removal = kind.removal().unwrap_or(Removal::ARCHIVE);
                report(resource, Outcome::Made(removal.past(), held.id.clone()));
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
