//! [`Accounts`]: the provider of every account of `accounts/`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use identity::{Root, Seed};
use provider::{Change, Outcome, Plan, Provider, Required};
use secrecy::SecretString;

use crate::cloudflare::{self, Cloudflare};
use crate::engine::{self, Provider as _, read};
use crate::error::Error;
use crate::files::{Files, TOKEN};
use crate::github::{self, Github};
use crate::google_cloud::{self, Compute, Costs, GoogleCloud};
use crate::http::{Call, Cause, Failure, Refusal};
use crate::locket::Locket;
use crate::resend::{self, Resend};

/// Returns the name of the provider whose directory of `accounts/` is `directory`.
pub(crate) fn provider(directory: &str) -> Option<&'static str> {
    [
        Cloudflare::NAME,
        Github::NAME,
        GoogleCloud::NAME,
        Resend::NAME,
    ]
    .into_iter()
    .find(|name| *name == directory)
}

/// Where each provider's API is reached: its own, or a test's fake.
#[derive(Debug, Clone)]
pub(crate) struct Endpoints {
    pub(crate) cloudflare: String,
    /// GitHub's API, its writes paced; a test's, unpaced.
    pub(crate) github: Option<String>,
    pub(crate) resend: String,
    pub(crate) google_cloud: google_cloud::Endpoints,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            cloudflare: cloudflare::API.to_owned(),
            github: None,
            resend: resend::API.to_owned(),
            google_cloud: google_cloud::Endpoints::default(),
        }
    }
}

/// The accounts of `accounts/`: Cloudflare's zones and its account's R2 buckets, GitHub's
/// organizations and users, Google Cloud's projects and Resend's teams, each a file of its
/// provider's grammar, reached with its provider's token.
///
/// As a [`Provider`], it holds them to what a locket requires and to what each account's file
/// declares of its own. A requirement no account can hold is left out of the plan's
/// [`satisfies`](Plan::satisfies), and its [`unmet`](Plan::unmet) says why. It borrows the key,
/// which derives the public key of each bucket's writer.
///
/// # Examples
///
/// ```no_run
/// # async fn plan(directory: &declaration::Accounts, root: &identity::Seed<identity::Root>,
/// #     required: &provider::Required) -> Result<(), Box<dyn std::error::Error>> {
/// use provider::Provider as _;
///
/// let accounts = accounts::Accounts::open(directory, root)?;
/// let plan = accounts.plan(required).await?;
/// for change in &plan.changes {
///     println!("{change}");
/// }
/// # Ok(())
/// # }
/// ```
pub struct Accounts<'a> {
    root: &'a Seed<Root>,
    files: Files,
    tokens: BTreeMap<&'static str, Call<SecretString>>,
    endpoints: Endpoints,
}

impl std::fmt::Debug for Accounts<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Accounts")
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl<'a> Accounts<'a> {
    /// Returns the accounts of `directory`, each provider's token opened under `root`.
    ///
    /// A token that fails to open fails its provider's accounts when they are read.
    ///
    /// # Errors
    ///
    /// [`Error::Layout`] for a file that is no account's, [`Error::Provider`] for a directory no
    /// provider names, and [`Error::File`] for an account's file its provider's grammar refuses.
    pub fn open(directory: &declaration::Accounts, root: &'a Seed<Root>) -> Result<Self, Error> {
        let files = Files::read(directory.directory())?;
        let tokens = (files.iter())
            .filter_map(|(directory, _, _)| provider(directory))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|provider| {
                let token = directory
                    .open(root, format!("{provider}/{TOKEN}"))
                    .map(|bytes| SecretString::from(String::from_utf8_lossy(&bytes).trim()))
                    .map_err(|error| {
                        Failure::Refused(Refusal::Token {
                            provider,
                            source: Cause::new(error),
                        })
                    });
                (provider, token)
            })
            .collect();
        Accounts::at(root, files, tokens, Endpoints::default())
    }

    /// Returns the accounts of `files`, reached with `tokens` against `endpoints`.
    ///
    /// # Errors
    ///
    /// [`Error::File`] for an account's file its provider's grammar refuses.
    pub(crate) fn at(
        root: &'a Seed<Root>,
        files: Files,
        tokens: BTreeMap<&'static str, Call<SecretString>>,
        endpoints: Endpoints,
    ) -> Result<Self, Error> {
        let accounts = Accounts {
            root,
            files,
            tokens,
            endpoints,
        };
        for (provider, account, table) in accounts.files.iter() {
            match provider {
                Cloudflare::NAME => drop(read::<Cloudflare>(account, table)?),
                Github::NAME => drop(read::<Github>(account, table)?),
                GoogleCloud::NAME => drop(read::<GoogleCloud>(account, table)?),
                Resend::NAME => drop(read::<Resend>(account, table)?),
                _ => unreachable!("an account's provider is one `provider` names"),
            }
        }
        Ok(accounts)
    }

    /// Returns the driver of `locket`'s machines of kind `google-cloud`, each in a project of
    /// `accounts/google-cloud/`.
    #[must_use]
    pub fn compute(&self, locket: &provider::Locket) -> Compute {
        Compute::new(
            locket,
            self.projects(),
            self.token(GoogleCloud::NAME),
            self.endpoints.google_cloud.clone(),
        )
    }

    /// Returns what the machines `machines`, each a host's table of kind `google-cloud`, cost in
    /// their projects: each project's billing export read for the last 30 days, or the price of
    /// its machine types where it states none.
    ///
    /// # Errors
    ///
    /// [`Error::Table`] for a table that breaks its grammar, [`Error::Project`] for a project no
    /// file states, and [`Error::NoProject`] when no machine runs in a project and no project
    /// names a billing export.
    pub async fn cost<'t>(
        &self,
        machines: impl IntoIterator<Item = (&'t identity::Name, &'t provider::Table)>,
    ) -> Result<Costs, Error> {
        google_cloud::cost::costs(
            machines,
            &self.projects(),
            self.token(GoogleCloud::NAME),
            &self.endpoints.google_cloud,
        )
        .await
    }

    /// Returns each project of `accounts/google-cloud/`, as its file states it.
    fn projects(&self) -> BTreeMap<String, google_cloud::Project> {
        (self.files.of(GoogleCloud::NAME))
            .map(|(account, table)| {
                let project =
                    read::<GoogleCloud>(account, table).expect("an opened account's file reads");
                (account.to_owned(), project)
            })
            .collect()
    }

    /// Returns `provider`'s token, or why it did not open.
    fn token(&self, provider: &str) -> Call<SecretString> {
        let absent = || {
            Failure::Refused(Refusal::NoToken {
                provider: provider.to_owned(),
            })
        };
        (self.tokens.get(provider))
            .cloned()
            .unwrap_or_else(|| Err(absent()))
    }

    /// Returns the engine's accounts of `locket`, each reached through its client.
    fn engine(&self, locket: Locket) -> engine::Accounts<'static> {
        let id = locket.owner.id.clone();
        let owner = locket.owner.clone();
        let intervals: BTreeMap<String, jiff::SignedDuration> = (locket.buckets.iter())
            .filter_map(|bucket| Some((format!("{}/{}", bucket.host, bucket.name), bucket.every?)))
            .collect();
        let mut accounts = engine::Accounts::new(locket);
        for (provider, account, table) in self.files.iter() {
            let token = self.token(provider);
            match provider {
                Cloudflare::NAME => {
                    let file =
                        read::<Cloudflare>(account, table).expect("an opened account's file reads");
                    let api = &self.endpoints.cloudflare;
                    let client = token.map(|token| {
                        cloudflare::kinds::Access::new(account, &file, token, api, Some(&id))
                    });
                    accounts.add::<Cloudflare>(account, file, client);
                }
                Github::NAME => {
                    let file =
                        read::<Github>(account, table).expect("an opened account's file reads");
                    let client = token.map(|token| match &self.endpoints.github {
                        Some(api) => github::Client::at(account, token, api),
                        None => github::Client::new(account, token),
                    });
                    accounts.add::<Github>(account, file, client);
                }
                GoogleCloud::NAME => {
                    let file = read::<GoogleCloud>(account, table)
                        .expect("an opened account's file reads");
                    let client = google_cloud::Client::new(
                        account,
                        owner.clone(),
                        file.number,
                        token.as_ref(),
                        &self.endpoints.google_cloud,
                    )
                    .map(|client| client.with_intervals(intervals.clone()));
                    accounts.add::<GoogleCloud>(account, file, client);
                }
                Resend::NAME => {
                    let file =
                        read::<Resend>(account, table).expect("an opened account's file reads");
                    let api = &self.endpoints.resend;
                    let client = token.map(|token| resend::Client::at(&token, api));
                    accounts.add::<Resend>(account, file, client);
                }
                _ => unreachable!("an account's provider is one `provider` names"),
            }
        }
        accounts
    }
}

#[async_trait]
impl Provider for Accounts<'_> {
    fn name(&self) -> &'static str {
        "accounts"
    }

    /// Reads every account and returns the changes that hold them to `required`.
    ///
    /// # Errors
    ///
    /// [`provider::Error::Refused`] when `required` asks what no account may hold, as two hosts
    /// naming one name, or an account's file refuses it; and the first account that
    /// fails to read, [`provider::Error::Unavailable`] where it did not answer.
    async fn plan(&self, required: &Required) -> provider::Result<Plan> {
        let locket = Locket::new(required, &self.files, self.root)?;
        let satisfies = locket.satisfies.clone();
        let unmet = (locket.unmet.iter())
            .map(|(requirement, unmet)| {
                let reason: Arc<dyn std::error::Error + Send + Sync> = Arc::new(unmet.clone());
                (requirement.clone(), reason)
            })
            .collect();
        let accounts = self.engine(locket);
        let observed = engine::observe(&accounts).await;
        let planned = engine::plan(&accounts, &observed);
        if let Some(failed) = planned.failed.into_iter().next() {
            let what = format!("`{}/{}`", failed.provider, failed.account);
            return Err(failed.failure.into_error(what));
        }
        let mut changes = Vec::new();
        let mut refused = Vec::new();
        for entry in &planned.entries {
            match &entry.change {
                engine::Change::Failed(failure) => refused.push(provider::Refused {
                    object: entry.address.to_string(),
                    reason: match failure {
                        Failure::Refused(Refusal::Foreign { owner, .. }) => {
                            provider::Reason::Foreign {
                                owner: owner.clone(),
                            }
                        }
                        failure => provider::Reason::Failed(Arc::new(failure.clone())),
                    },
                }),
                _ => changes.push(entry.change()),
            }
        }
        let notes = (planned.notes.into_iter())
            .map(|note| format!("{}/{}: {}", note.provider, note.account, note.text))
            .collect();
        Ok(Plan {
            changes,
            satisfies,
            unmet,
            notes,
            unchanged: planned.unchanged,
            refused,
        })
    }

    /// Makes the changes of `plan` that the accounts, read again, still hold as it does.
    ///
    /// # Errors
    ///
    /// [`provider::Error::Refused`] when `required` asks what no account may hold, and the first
    /// account that fails to read again, [`provider::Error::Unavailable`] where it did not answer.
    async fn apply(
        &self,
        required: &Required,
        plan: &Plan,
        report: &mut (dyn for<'c> FnMut(&'c Change, &'c Outcome) + Send),
    ) -> provider::Result<()> {
        let locket = Locket::new(required, &self.files, self.root)?;
        let accounts = self.engine(locket);
        let shown: BTreeMap<String, &Change> = (plan.changes.iter())
            .map(|change| (change.object.clone(), change))
            .collect();
        let mut reported = BTreeSet::new();
        let seen = |entry: &engine::Entry| {
            let change = entry.change();
            shown
                .get(&change.object)
                .is_some_and(|shown| **shown == change)
        };
        let (_, failed) = engine::apply(&accounts, seen, |address, outcome| {
            let object = address.to_string();
            if let Some(change) = shown.get(&object) {
                report(change, &outcome_of(outcome));
                reported.insert(object);
            }
        })
        .await;
        if let Some(failed) = failed.into_iter().next() {
            let what = format!("`{}/{}`", failed.provider, failed.account);
            return Err(failed.failure.into_error(what));
        }
        for (object, change) in &shown {
            if !reported.contains(object) {
                report(
                    change,
                    &Outcome::Left(String::from("agrees since the plan")),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

/// Returns the engine's outcome as the provider interface's.
fn outcome_of(outcome: &engine::Outcome) -> Outcome {
    match outcome {
        engine::Outcome::Made(_, id) => Outcome::Done(Some(id.clone())),
        engine::Outcome::Absent(_) => Outcome::Done(None),
        engine::Outcome::Left(why) => Outcome::Left(why.clone()),
        engine::Outcome::Failed(failure) => Outcome::Failed(Box::new(failure.clone())),
    }
}
