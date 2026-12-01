//! [`Accounts`]: the declared accounts with their clients, which read what each account holds
//! and make the plan's changes in one pass.
//!
//! The pass plans again first, and makes only a change that is the one the owner was shown: a
//! resource whose entry differs is left alone and said to have changed since the plan. It makes
//! each account's changes on their own: one step for each kind in the order of
//! [`Step`](crate::kind::Step), creating, updating and replacing, then one for each kind in
//! reverse, deleting and archiving, each replacement, asked update and removal only once agreed
//! to; a resource whose question is not agreed to is left as held. Each change is one or two calls
//! through the account's [`DynProvider`] within [`LIMIT`], whose answer is compared with what was
//! sent: a field the provider accepted and did not set, or an object created under a name its
//! declaration does not find, fails the change. A removal the provider answers absent, or whose
//! object the new plan no longer finds, is done. A change that fails stops its account, and a
//! kind whose plan holds a failure makes no change in its account; the other accounts and kinds
//! go on, and the next plan reads what the accounts then hold.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};
use std::time::Duration;

use futures_util::future::join_all;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::Value as Json;

use crate::declaration::{Declaration, File};
use crate::error::{Error, Result};
use crate::http::{Call, Failure, Pace};
use crate::kind::{ARCHIVED, Phase, Removal, Step};
use crate::plan::{Change, Entry, Fields, Held, Listed, Plan, differences, joined, shown};
use crate::provider::DynProvider;
use crate::resource::{Provider, Resource};
use crate::{cloudflare, github, google_workspace, resend};

/// How long an account's read, and one change, has to finish: longer than a request waits out
/// its rate limits ([`http::LIMITED`](crate::http::LIMITED)).
const LIMIT: Duration = Duration::from_secs(300);

/// Returns what `call`, an account's read or one change, returns within [`LIMIT`], or the
/// failure of a call whose outcome is unknown.
async fn bounded<T>(call: impl Future<Output = Call<T>>) -> Call<T> {
    tokio::time::timeout(LIMIT, call).await.unwrap_or_else(|_| {
        Err(Failure::Unknown(format!(
            "did not finish within {}; plan again to read what the provider holds",
            jiff::fmt::friendly::SpanPrinter::new().unsigned_duration_to_string(&LIMIT)
        )))
    })
}

/// The clients of one provider's accounts, by account, or why its token failed.
type Clients = Call<BTreeMap<String, Box<dyn DynProvider>>>;

/// The declared accounts, each provider's with its token opened, or why it could not be, and the
/// declaration they hold.
#[derive(Debug)]
pub struct Accounts {
    clients: BTreeMap<Provider, Clients>,
    declaration: Declaration,
}

impl Declaration {
    /// Opens each account's client with its provider's token, which `token` returns opened, once
    /// per provider, or says why it fails to open, and the token's [`Pace`], shared by the
    /// provider's accounts. A provider whose token fails, or fails to read as its credential, is
    /// held with why, and none of its accounts is read.
    #[must_use]
    pub fn open<E: std::error::Error>(
        &self,
        mut token: impl FnMut(Provider) -> Result<SecretString, E>,
    ) -> Accounts {
        let providers: BTreeSet<Provider> = self
            .accounts
            .keys()
            .map(|(provider, _)| *provider)
            .collect();
        let clients = providers
            .into_iter()
            .map(|provider| {
                let pace = Pace::new(provider.write_gap());
                let opened = token(provider)
                    .map_err(|error| refused(&error))
                    .and_then(|token| {
                        self.accounts
                            .iter()
                            .filter(|((of, _), _)| *of == provider)
                            .map(|((_, account), file)| {
                                Ok((account.clone(), client(file, account, &token, &pace)?))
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
/// token's `pace`.
fn client(
    file: &File,
    account: &str,
    token: &SecretString,
    pace: &Pace,
) -> Call<Box<dyn DynProvider>> {
    let text = token.expose_secret();
    let bearer = || SecretString::from(text.trim().to_owned());
    Ok(match file {
        File::Cloudflare(_) => Box::new(cloudflare::Client::new(account, bearer())),
        File::Github(_) => Box::new(github::Client::new(account, bearer(), pace.clone())),
        File::Resend(_) => Box::new(resend::Client::new(account, bearer())),
        File::GoogleWorkspace(file) => Box::new(
            google_workspace::Client::new(account, file, text).map_err(|error| refused(&error))?,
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

impl Accounts {
    /// Lists what each account holds, the accounts at once, each within its bound: the kinds its
    /// provider creates on request and those it declares.
    pub(crate) async fn read(&self) -> Held {
        let mut held = Held::new();
        for (provider, clients) in &self.clients {
            let clients = match clients {
                Ok(clients) => clients,
                Err(failure) => {
                    held.insert(*provider, Err(failure.clone()));
                    continue;
                }
            };
            let reads = clients.iter().map(|(account, client)| async move {
                let scope = self.declaration.scope(*provider, account);
                let read = bounded(client.read(&scope)).await;
                (account.clone(), read)
            });
            held.insert(*provider, Ok(join_all(reads).await.into_iter().collect()));
        }
        held
    }

    /// Reads each account and returns the plan of the declaration against what it holds.
    pub async fn plan(&self) -> Plan {
        Plan::new(&self.declaration.resources, &self.read().await)
    }

    /// Plans again, and makes the changes of `plan` that the new plan holds the same, account
    /// by account, each replacement, asked update and removal only when `agreed` names its
    /// resource. Reports each change made as its resource, its word (`created`, `updated`,
    /// `deleted`, its kind's archiving as `archived` or `suspended`, `absent`, `left` or
    /// `failed`) and its detail; a resource whose entry changed since `plan` is left alone and
    /// reported `left` with its new entry, and an agreed removal whose object the new plan no
    /// longer holds is reported `absent` `already`.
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
        mut report: impl FnMut(&Resource, &'static str, String),
    ) -> Result<()> {
        type Phases<'a> = BTreeMap<Phase, Vec<&'a Entry>>;
        let now = self.plan().await;
        let mut stopped: Vec<String> = now
            .unread()
            .iter()
            .map(|(subject, failure)| format!("{subject}, unread: {}", failure.message()))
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
            stopped.extend(blocked.iter().map(|step| {
                format!("{provider}/{account} at {step}, as its plan holds a failure")
            }));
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
                        report(&entry.resource, "absent", String::from("already"));
                        continue;
                    }
                    if plan.entry(&entry.resource) != Some(*entry) {
                        let now = format!("{} {}", entry.word(), entry.detail());
                        report(
                            &entry.resource,
                            "left",
                            format!("changed since the plan, now {}", now.trim_end()),
                        );
                        stopped.push(format!("{} changed since the plan", entry.resource));
                        continue;
                    }
                    let made = bounded(self.change(entry, agreed, &mut report)).await;
                    let Err(failure) = made else {
                        continue;
                    };
                    report(&entry.resource, "failed", failure.to_string());
                    let rest: Vec<String> = phases
                        .range((Excluded(*phase), Unbounded))
                        .map(|(phase, _)| phase.to_string())
                        .collect();
                    stopped.push(if rest.is_empty() {
                        format!("{provider}/{account} at {phase}")
                    } else {
                        format!(
                            "{provider}/{account} at {phase}: {} did not run",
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

    /// Makes `entry`'s change through its account's client, a replacement, an update that asks
    /// or a removal only when `agreed`, and reports it. An update or a replacement not agreed to
    /// leaves the resource as held, every field of it, and says so. A removal, or a
    /// replacement's deletion, that the provider answers absent is done, and says so.
    async fn change(
        &self,
        entry: &Entry,
        agreed: bool,
        report: &mut impl FnMut(&Resource, &'static str, String),
    ) -> Call<()> {
        let resource = &entry.resource;
        let kind = &resource.kind;
        match &entry.change {
            Change::Failed(failure) => Err(failure.clone()),
            Change::Create(fields) => {
                let created = self.client(resource)?.create(kind, fields).await?;
                applied(resource, fields, &created)?;
                report(resource, "created", shown(fields));
                Ok(())
            }
            Change::Update { differences, .. } | Change::Replace { differences, .. }
                if !agreed && entry.question().is_some() =>
            {
                report(
                    resource,
                    "left",
                    format!("as held: {}", joined(differences)),
                );
                Ok(())
            }
            Change::Update { held, differences } => {
                let fields: Fields<Json> = differences
                    .iter()
                    .map(|difference| (difference.field.clone(), difference.declared.clone()))
                    .collect();
                let updated = self.client(resource)?.update(kind, held, &fields).await?;
                applied(resource, &fields, &updated)?;
                report(resource, "updated", shown(&fields));
                Ok(())
            }
            Change::Replace { held, fields, .. } => {
                self.delete(resource, held, report).await?;
                let created = self.client(resource)?.create(kind, fields).await?;
                applied(resource, fields, &created)?;
                report(resource, "created", shown(fields));
                Ok(())
            }
            Change::Undeclared(held) if agreed && kind.archives() => {
                let archived = Fields::from([(String::from(ARCHIVED), Json::Bool(true))]);
                match self.client(resource)?.update(kind, held, &archived).await {
                    Ok(updated) => {
                        applied(resource, &archived, &updated)?;
                        let removal = kind.removal().unwrap_or(Removal::ARCHIVE);
                        report(resource, removal.past(), held.id.clone());
                    }
                    Err(Failure::Absent(message)) => absent(resource, message, report),
                    Err(failure) => return Err(failure),
                }
                Ok(())
            }
            Change::Undeclared(held) if agreed => self.delete(resource, held, report).await,
            Change::Unchanged | Change::Undeclared(_) => Ok(()),
        }
    }

    /// Deletes `resource`, held as `held`, and reports it deleted, or already absent when its
    /// provider answers so.
    async fn delete(
        &self,
        resource: &Resource,
        held: &Listed,
        report: &mut impl FnMut(&Resource, &'static str, String),
    ) -> Call<()> {
        match self
            .client(resource)?
            .delete(&resource.kind, &held.id)
            .await
        {
            Ok(()) => report(resource, "deleted", held.id.clone()),
            Err(Failure::Absent(message)) => absent(resource, message, report),
            Err(failure) => return Err(failure),
        }
        Ok(())
    }

    /// Returns the client of `resource`'s account, or why it has none.
    fn client(&self, resource: &Resource) -> Call<&dyn DynProvider> {
        let clients = self
            .clients
            .get(&resource.kind.provider())
            .ok_or_else(|| Failure::Refused(String::from("its provider is not declared")))?;
        let clients = clients.as_ref().map_err(Clone::clone)?;
        clients
            .get(&resource.account)
            .map(AsRef::as_ref)
            .ok_or_else(|| Failure::Refused(String::from("its account is not declared")))
    }
}

/// Reports `resource` already absent, as its provider answered with `message`.
fn absent(
    resource: &Resource,
    message: String,
    report: &mut impl FnMut(&Resource, &'static str, String),
) {
    report(resource, "absent", format!("already; {message}"));
}

/// Returns the failure of a change of `resource` whose provider accepted `sent` and holds `held`:
/// when `held` is under a name `resource` does not find, which the next plan would create again;
/// or when a field of `sent` the provider sets before its call returns does not agree with what
/// `held` holds, as the kind compares them.
fn applied(resource: &Resource, sent: &Fields<Json>, held: &Listed) -> Call<()> {
    let kind = &resource.kind;
    if !kind.names(&held.kind) {
        let named = Resource {
            account: resource.account.clone(),
            kind: held.kind.clone(),
        };
        return Err(Failure::Kept(format!(
            "{} holds it as {named}, which its declared name does not find; the next plan \
             would create it again",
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
    if kept.is_empty() {
        return Ok(());
    }
    Err(Failure::Kept(format!(
        "{} accepted the change and kept {}",
        kind.provider(),
        shown(
            kept.iter()
                .map(|difference| (&difference.field, &difference.held))
        )
    )))
}

#[cfg(test)]
mod tests;
