//! [`Accounts`]: the accounts of every provider, each with its file and its opened client.

use std::collections::BTreeMap;
use std::fmt;

use futures_util::future::LocalBoxFuture;

use super::Error;
use super::kind::{Context, Provider};
use super::observed::{AccountHeld, Effect, Observed};
use super::plan::{Change, Entry};
use super::registry::Ops;
use crate::Outcome;
use crate::http::{Call, Failure};

/// What one account's plan decides.
pub(super) struct Planned {
    pub(super) entries: Vec<Entry>,
    pub(super) notes: Vec<String>,
}

/// One account, erased over its provider.
pub(super) trait Account {
    fn provider(&self) -> &'static str;

    fn name(&self) -> &str;

    /// Lists each kind, in order, stopping at the first failure.
    fn observe(&self) -> LocalBoxFuture<'_, Result<AccountHeld, Failure>>;

    /// Decides the account's changes against `observed`.
    fn plan(&self, observed: &Observed) -> Result<Planned, Failure>;

    /// Makes the change of `entry`, which this account planned.
    fn run<'a>(&'a self, entry: &'a Entry) -> LocalBoxFuture<'a, (Vec<Effect>, Outcome)>;

    /// Returns the failure of the change of `entry` once made: what the account then holds,
    /// `observed`, still differs from what it declares.
    fn check(&self, entry: &Entry, observed: &Observed) -> Option<Failure> {
        let planned = match self.plan(observed) {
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

    fn observe(&self) -> LocalBoxFuture<'_, Result<AccountHeld, Failure>> {
        Box::pin(async move {
            let client = self.client.as_ref().map_err(Clone::clone)?;
            let mut held = AccountHeld {
                kinds: BTreeMap::new(),
            };
            for ops in &self.kinds {
                let mut observed = Observed::default();
                observed.insert(P::NAME, self.name.clone(), Ok(held.clone()));
                let cx = Context {
                    account: &self.name,
                    file: &self.file,
                    observed: &observed,
                };
                let listed = ops
                    .list(client, &cx)
                    .await
                    .map_err(|failure| failure.context(ops.name()))?;
                held.kinds.insert(ops.name(), listed);
            }
            Ok(held)
        })
    }

    fn plan(&self, observed: &Observed) -> Result<Planned, Failure> {
        let held = match observed.account(P::NAME, &self.name) {
            Some(Ok(held)) => held,
            Some(Err(failure)) => return Err(failure.clone()),
            None => return Err(Failure::Unknown(String::from("not read"))),
        };
        let cx = Context {
            account: &self.name,
            file: &self.file,
            observed,
        };
        let mut entries = Vec::new();
        let mut backward = Vec::new();
        let mut notes = Vec::new();
        for ops in &self.kinds {
            let planned = ops.plan(&cx, held)?;
            entries.extend(planned.forward);
            backward.push(planned.backward);
            notes.extend(planned.notes);
        }
        entries.extend(backward.into_iter().rev().flatten());
        Ok(Planned { entries, notes })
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
}

/// The accounts of every provider, each with its file and its client, which borrow for `'c`.
#[derive(Default)]
pub struct Accounts<'c> {
    accounts: BTreeMap<(&'static str, String), Box<dyn Account + 'c>>,
}

impl<'c> Accounts<'c> {
    /// Returns no accounts.
    #[must_use]
    pub fn new() -> Self {
        Accounts {
            accounts: BTreeMap::new(),
        }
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

/// Returns `text`, the file of `account` of provider `P`, read as `P`'s grammar.
///
/// # Errors
///
/// [`Error::File`] if `text` does not read as `P`'s grammar.
pub fn read<P: Provider>(account: &str, text: &str) -> Result<P::Account, Error>
where
    P::Account: serde::de::DeserializeOwned,
{
    toml::from_str(text).map_err(|source| Error::File {
        provider: P::NAME,
        account: account.to_owned(),
        source,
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
