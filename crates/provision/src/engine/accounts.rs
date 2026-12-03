//! [`Accounts`]: the accounts of every provider, each with its file and its opened client.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;

use futures_util::future::LocalBoxFuture;

use super::Error;
use super::apply::Outcome;
use super::kind::{Context, Provider};
use super::observed::{AccountHeld, Effect, Observed};
use super::plan::{Change, Entry, Note};
use super::registry::Ops;
use crate::http::{Call, Failure};
use crate::locket::Locket;

/// What one account's plan decides.
pub(super) struct Planned {
    pub(super) entries: Vec<Entry>,
    pub(super) notes: Vec<Note>,
    pub(super) unchanged: usize,
}

/// One account, erased over its provider.
pub(super) trait Account {
    fn provider(&self) -> &'static str;

    fn name(&self) -> &str;

    /// Returns the account's file, a `P::Account`.
    fn file(&self) -> &dyn Any;

    /// Lists each kind, in order; `accounts` holds this one. A kind whose list fails holds the
    /// failure, and so does each kind it comes before, which is not listed. Fails when the
    /// account's client did not open.
    fn observe<'a>(
        &'a self,
        accounts: &'a Accounts<'a>,
    ) -> LocalBoxFuture<'a, Result<AccountHeld, Failure>>;

    /// Decides the account's changes against `observed`; `accounts` holds this one.
    fn plan(&self, accounts: &Accounts<'_>, observed: &Observed) -> Result<Planned, Failure>;

    /// Makes the change of `entry`, which this account planned.
    fn run<'a>(&'a self, entry: &'a Entry) -> LocalBoxFuture<'a, (Vec<Effect>, Outcome)>;

    /// Returns whether a change of `kind` waits on `failed`, a kind of the account: it is that
    /// kind or comes after it.
    fn follows(&self, kind: &str, failed: &str) -> bool;

    /// Returns the failure of the change of `entry` once made: what the account then holds,
    /// `observed`, still differs from what it declares.
    fn check(
        &self,
        accounts: &Accounts<'_>,
        entry: &Entry,
        observed: &Observed,
    ) -> Option<Failure> {
        let planned = match self.plan(accounts, observed) {
            Ok(planned) => planned,
            Err(failure) => return Some(failure),
        };
        let left = planned
            .entries
            .into_iter()
            .find(|left| left.address == entry.address)?;
        match left.change {
            Change::Update(differences) | Change::Replace(differences) => {
                let kept: Vec<String> = differences.iter().map(ToString::to_string).collect();
                Some(Failure::Kept(format!(
                    "the provider accepted the change and holds {}",
                    kept.join(", ")
                )))
            }
            Change::Create => Some(Failure::Kept(String::from(
                "the provider accepted the change and holds no such object",
            ))),
            Change::Delete | Change::Retire => Some(Failure::Kept(String::from(
                "the provider accepted the change and still holds the object",
            ))),
            Change::Failed(failure) => Some(failure),
            Change::Pending(_) => None,
        }
    }
}

/// An account of provider `P`, whose client borrows for `'c`.
struct Bound<'c, P: Provider> {
    name: String,
    file: P::Account,
    client: Call<P::Client<'c>>,
    kinds: Vec<Box<dyn Ops<P>>>,
}

impl<P: Provider> Account for Bound<'_, P> {
    fn provider(&self) -> &'static str {
        P::NAME
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn file(&self) -> &dyn Any {
        &self.file
    }

    fn observe<'a>(
        &'a self,
        accounts: &'a Accounts<'a>,
    ) -> LocalBoxFuture<'a, Result<AccountHeld, Failure>> {
        Box::pin(async move {
            let client = self.client.as_ref().map_err(Clone::clone)?;
            P::reread(client);
            let mut held = AccountHeld {
                kinds: BTreeMap::new(),
            };
            for ops in &self.kinds {
                let failed = (ops.after().iter())
                    .find_map(|after| held.kinds.get(after)?.as_ref().err().cloned());
                if let Some(failure) = failed {
                    held.kinds.insert(ops.name(), Err(failure));
                    continue;
                }
                let mut observed = Observed::default();
                observed.insert(P::NAME, self.name.clone(), Ok(held.clone()));
                let cx = Context {
                    account: &self.name,
                    file: &self.file,
                    accounts,
                    observed: &observed,
                };
                let listed = ops
                    .list(client, &cx)
                    .await
                    .map_err(|failure| failure.context(ops.name()));
                held.kinds.insert(ops.name(), listed);
            }
            Ok(held)
        })
    }

    fn plan(&self, accounts: &Accounts<'_>, observed: &Observed) -> Result<Planned, Failure> {
        let held = match observed.account(P::NAME, &self.name) {
            Some(Ok(held)) => held,
            Some(Err(failure)) => return Err(failure.clone()),
            None => return Err(Failure::Unknown(String::from("not read"))),
        };
        let cx = Context {
            account: &self.name,
            file: &self.file,
            accounts,
            observed,
        };
        let mut entries = Vec::new();
        let mut backward = Vec::new();
        let mut notes = Vec::new();
        let mut unchanged = 0;
        for ops in &self.kinds {
            let planned = ops.plan(&cx, held)?;
            entries.extend(planned.forward);
            backward.push(planned.backward);
            notes.extend(planned.notes);
            unchanged += planned.unchanged;
        }
        entries.extend(backward.into_iter().rev().flatten());
        Ok(Planned {
            entries,
            notes,
            unchanged,
        })
    }

    fn run<'a>(&'a self, entry: &'a Entry) -> LocalBoxFuture<'a, (Vec<Effect>, Outcome)> {
        Box::pin(async move {
            let client = match &self.client {
                Ok(client) => client,
                Err(failure) => return (Vec::new(), Outcome::Failed(failure.clone())),
            };
            let ops = self
                .kinds
                .iter()
                .find(|ops| ops.name() == entry.address.kind)
                .expect("an entry names a kind of the account that planned it");
            ops.run(client, entry).await
        })
    }

    fn follows(&self, kind: &str, failed: &str) -> bool {
        kind == failed
            || (self.kinds.iter())
                .find(|ops| ops.name() == kind)
                .is_some_and(|ops| ops.after().iter().any(|after| self.follows(after, failed)))
    }
}

/// The accounts of every provider, each with its file and its client, which borrow for `'c`,
/// and the locket whose hosts declare objects of them.
#[derive(Default)]
pub struct Accounts<'c> {
    locket: Option<Locket>,
    accounts: BTreeMap<(&'static str, String), Box<dyn Account + 'c>>,
}

impl<'c> Accounts<'c> {
    /// Returns no accounts, of `locket`, none when its hosts did not evaluate.
    #[must_use]
    pub fn new(locket: Option<Locket>) -> Self {
        Accounts {
            locket,
            accounts: BTreeMap::new(),
        }
    }

    /// Returns the locket, none when its hosts did not evaluate.
    #[must_use]
    pub fn locket(&self) -> Option<&Locket> {
        self.locket.as_ref()
    }

    /// Returns each account of provider `P`, by name, with its file.
    pub fn files<P: Provider>(&self) -> impl Iterator<Item = (&str, &P::Account)> {
        self.accounts
            .iter()
            .filter(|((provider, _), _)| *provider == P::NAME)
            .filter_map(|((_, name), account)| {
                let file = account.file().downcast_ref::<P::Account>()?;
                Some((name.as_str(), file))
            })
    }

    /// Adds `account` of provider `P`, whose file is `file`, reached through `client`. An account
    /// whose client failed to open is held, and fails when read.
    ///
    /// # Errors
    ///
    /// [`Error::Duplicate`] if the account is added; [`Error::Unknown`] or [`Error::Cycle`] if
    /// `P`'s kinds cannot be ordered.
    pub fn add<P: Provider>(
        &mut self,
        account: &str,
        file: P::Account,
        client: Call<P::Client<'c>>,
    ) -> Result<(), Error> {
        let kinds = P::kinds().ordered()?;
        let key = (P::NAME, account.to_owned());
        if self.accounts.contains_key(&key) {
            return Err(Error::Duplicate {
                provider: P::NAME,
                account: key.1,
            });
        }
        self.accounts.insert(
            key,
            Box::new(Bound::<'c, P> {
                name: account.to_owned(),
                file,
                client,
                kinds,
            }),
        );
        Ok(())
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &(dyn Account + 'c)> {
        self.accounts.values().map(|account| &**account)
    }

    pub(super) fn find(
        &self,
        provider: &'static str,
        account: &str,
    ) -> Option<&(dyn Account + 'c)> {
        self.accounts
            .get(&(provider, account.to_owned()))
            .map(|account| &**account)
    }
}

/// Returns `table`, the file of `account` of provider `P`, read as `P`'s grammar.
///
/// # Errors
///
/// [`Error::File`] if `table` does not read as `P`'s grammar.
pub fn read<P: Provider>(account: &str, table: &toml::Table) -> Result<P::Account, Error>
where
    P::Account: serde::de::DeserializeOwned,
{
    table.clone().try_into().map_err(|source| Error::File {
        provider: P::NAME,
        account: account.to_owned(),
        source: Box::new(source),
    })
}

impl fmt::Debug for Accounts<'_> {
    /// Writes each account as `<provider>/<account>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(
                self.accounts
                    .keys()
                    .map(|(provider, account)| format!("{provider}/{account}")),
            )
            .finish()
    }
}
