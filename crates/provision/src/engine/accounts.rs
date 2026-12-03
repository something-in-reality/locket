//! [`Accounts`]: the accounts of every provider, each with its file and its opened client.

use std::collections::BTreeMap;
use std::fmt;

use futures_util::future::LocalBoxFuture;
use secrecy::SecretString;

use super::Error;
use super::kind::{Context, Provider};
use super::observed::{AccountHeld, Effect, Observed};
use super::plan::Entry;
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
}

/// An account of provider `P`.
struct Bound<P: Provider> {
    name: String,
    file: P::Account,
    client: Call<P::Client>,
    kinds: Vec<Box<dyn Ops<P>>>,
}

impl<P: Provider> Account for Bound<P> {
    fn provider(&self) -> &'static str {
        P::NAME
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn observe(&self) -> LocalBoxFuture<'_, Result<AccountHeld, Failure>> {
        Box::pin(async move {
            let client = self.client.as_ref().map_err(Clone::clone)?;
            let mut kinds = BTreeMap::new();
            for ops in &self.kinds {
                let listed = ops
                    .list(client)
                    .await
                    .map_err(|failure| failure.context(ops.name()))?;
                kinds.insert(ops.name(), listed);
            }
            Ok(AccountHeld { kinds })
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

/// The accounts of every provider, each with its parsed file and its client.
#[derive(Default)]
pub struct Accounts {
    accounts: BTreeMap<(&'static str, String), Box<dyn Account>>,
}

impl Accounts {
    /// Returns no accounts.
    #[must_use]
    pub fn new() -> Self {
        Accounts::default()
    }

    /// Adds `account` of provider `P`, whose file reads as `file`, opened with `token`. An
    /// account whose client fails to open is held, and fails when read.
    ///
    /// # Errors
    ///
    /// [`Error::File`] if `file` does not read as `P`'s grammar; [`Error::Duplicate`] if the
    /// account is added; [`Error::Unknown`] or [`Error::Cycle`] if `P`'s kinds cannot be ordered.
    pub fn add<P: Provider>(
        &mut self,
        account: &str,
        file: &str,
        token: SecretString,
    ) -> Result<(), Error> {
        let kinds = P::kinds().ordered()?;
        let key = (P::NAME, account.to_owned());
        if self.accounts.contains_key(&key) {
            return Err(Error::Duplicate {
                provider: P::NAME,
                account: key.1,
            });
        }
        let file: P::Account = toml::from_str(file).map_err(|source| Error::File {
            provider: P::NAME,
            account: account.to_owned(),
            source,
        })?;
        let client = P::open(account, &file, token);
        self.accounts.insert(
            key,
            Box::new(Bound::<P> {
                name: account.to_owned(),
                file,
                client,
                kinds,
            }),
        );
        Ok(())
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &dyn Account> {
        self.accounts.values().map(|account| &**account)
    }

    pub(super) fn find(&self, provider: &'static str, account: &str) -> Option<&dyn Account> {
        self.accounts
            .get(&(provider, account.to_owned()))
            .map(|account| &**account)
    }
}

impl fmt::Debug for Accounts {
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
