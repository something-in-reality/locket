//! [`Accounts`]: the declared accounts with their clients, which read what each account holds
//! and make the plan's changes in one pass.
//!
//! The pass runs one step for each kind in the order of [`Step`](crate::kind::Step), creating,
//! updating and replacing, then one for each kind in reverse, deleting and archiving what was
//! agreed to: Cloudflare's, GitHub's, Resend's and Google Workspace's kinds, then their
//! deletions. Each change is one or two calls through the account's [`DynProvider`]. The first
//! change that fails stops the pass; the next plan reads what the accounts then hold.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};
use std::time::Duration;

use futures_util::future::join_all;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::Value as Json;

use crate::declaration::{Declaration, File};
use crate::error::{Error, Result};
use crate::http::{Call, Failure};
use crate::kind::{ARCHIVED, Phase};
use crate::plan::{Change, Entry, Fields, Held, Plan, shown};
use crate::provider::DynProvider;
use crate::resource::{Provider, Resource};
use crate::{cloudflare, github, google_workspace, resend};

/// How long an account has to answer its listing.
const READ: Duration = Duration::from_secs(60);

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
    /// per provider, or says why it fails to open. A provider whose token fails, or fails to read
    /// as its credential, is held with why, and none of its accounts is read.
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
                let opened = token(provider)
                    .map_err(|error| refused(&error))
                    .and_then(|token| {
                        self.accounts
                            .iter()
                            .filter(|((of, _), _)| *of == provider)
                            .map(|((_, account), file)| {
                                Ok((account.clone(), client(file, account, &token)?))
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

/// Returns the client of `account`, declared as `file`, with its provider's `token`.
fn client(file: &File, account: &str, token: &SecretString) -> Call<Box<dyn DynProvider>> {
    let text = token.expose_secret();
    let bearer = || SecretString::from(text.trim().to_owned());
    Ok(match file {
        File::Cloudflare(_) => Box::new(cloudflare::Client::new(account, bearer())),
        File::Github(_) => Box::new(github::Client::new(account, bearer())),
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
                let read = tokio::time::timeout(READ, client.read(&scope))
                    .await
                    .unwrap_or_else(|_| {
                        Err(Failure::Unknown(format!(
                            "did not answer within {} s",
                            READ.as_secs()
                        )))
                    });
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

    /// Makes the changes of `plan`, each replacement and removal only when `agreed` names its
    /// resource, and reports each change made as its resource, its word (`created`, `updated`,
    /// `deleted`, `archived` or `failed`) and its detail.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`] when a change fails: the pass stops at its step.
    pub async fn pass(
        &self,
        plan: &Plan,
        agreed: &BTreeSet<Resource>,
        mut report: impl FnMut(&Resource, &'static str, String),
    ) -> Result<()> {
        let mut phases: BTreeMap<Phase, Vec<&Entry>> = BTreeMap::new();
        for entry in plan {
            phases.entry(entry.phase()).or_default().push(entry);
        }
        for (phase, entries) in &phases {
            for entry in entries {
                let failure = match self.change(entry, agreed, &mut report).await {
                    Ok(()) => continue,
                    Err(failure) => failure,
                };
                report(&entry.resource, "failed", failure.to_string());
                let rest = phases
                    .range((Excluded(*phase), Unbounded))
                    .map(|(phase, _)| phase.to_string())
                    .collect();
                return Err(Error::Stopped {
                    step: phase.to_string(),
                    rest,
                });
            }
        }
        Ok(())
    }

    /// Makes `entry`'s change through its account's client, as `agreed` agrees to it, and
    /// reports it.
    async fn change(
        &self,
        entry: &Entry,
        agreed: &BTreeSet<Resource>,
        report: &mut impl FnMut(&Resource, &'static str, String),
    ) -> Call<()> {
        let resource = &entry.resource;
        let kind = &resource.kind;
        let agreed = agreed.contains(resource);
        let declared = entry.declared.as_ref();
        let held = entry.held.as_ref();
        match (&entry.change, declared, held) {
            (Change::Failed(failure), ..) => Err(failure.clone()),
            (Change::Create, Some(fields), _) => {
                self.client(resource)?.create(kind, fields).await?;
                report(resource, "created", shown(fields));
                Ok(())
            }
            (Change::Update(differences), _, Some(held)) => {
                let fields: Fields<Json> = differences
                    .iter()
                    .map(|difference| (difference.field.clone(), difference.declared.clone()))
                    .collect();
                self.client(resource)?.update(kind, held, &fields).await?;
                report(resource, "updated", shown(&fields));
                Ok(())
            }
            (Change::Replace(_), Some(fields), Some(held)) if agreed => {
                let client = self.client(resource)?;
                client.delete(kind, &held.id).await?;
                report(resource, "deleted", held.id.clone());
                client.create(kind, fields).await?;
                report(resource, "created", shown(fields));
                Ok(())
            }
            (Change::Replace(_), ..) => Err(Failure::Refused(format!(
                "its replacement deletes it; agree at a terminal or with --delete '{resource}'"
            ))),
            (Change::Undeclared, _, Some(held)) if agreed && kind.archives() => {
                let archived = Fields::from([(String::from(ARCHIVED), Json::Bool(true))]);
                self.client(resource)?.update(kind, held, &archived).await?;
                report(resource, "archived", held.id.clone());
                Ok(())
            }
            (Change::Undeclared, _, Some(held)) if agreed => {
                self.client(resource)?.delete(kind, &held.id).await?;
                report(resource, "deleted", held.id.clone());
                Ok(())
            }
            (Change::Unchanged | Change::Undeclared, ..) => Ok(()),
            (Change::Create | Change::Update(_), ..) => Err(Failure::Refused(String::from(
                "the plan holds no declaration or held object of it",
            ))),
        }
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

#[cfg(test)]
mod tests;
