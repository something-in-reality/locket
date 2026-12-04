//! [`Observed`]: what each account held when it was last read, and the [`Address`] of an object.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;

use super::kind::{Held, Kind, Provider};
use crate::http::Failure;

/// Where an object is: its provider, account, kind and key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Address {
    /// The provider's name.
    pub(crate) provider: &'static str,
    /// The account.
    pub(crate) account: String,
    /// The kind's name.
    pub(crate) kind: &'static str,
    /// The object's key, as it prints.
    pub(crate) key: String,
}

impl Address {
    /// Returns the address of the object of kind `K` at `key` in `account`.
    #[must_use]
    pub(crate) fn of<K: Kind>(account: &str, key: &K::Key) -> Address {
        Address {
            provider: <K::Provider as Provider>::NAME,
            account: account.to_owned(),
            kind: K::NAME,
            key: key.to_string(),
        }
    }
}

impl fmt::Display for Address {
    /// Writes `<provider>/<account>/<kind>/<key>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{}/{}/{}",
            self.provider, self.account, self.kind, self.key
        )
    }
}

/// One kind's objects of an account, erased.
pub(super) trait Listed: Any + fmt::Debug + Send + Sync {
    fn clone_box(&self) -> Box<dyn Listed>;
    /// Holds `held`, a `Held<K>` of the listed kind, in place of the object of its id, which the
    /// list may have keyed otherwise ([`Kind::matched`](super::Kind::matched)).
    fn put(&mut self, held: Box<dyn Any + Send + Sync>);
    /// Drops the object whose key prints as `key`.
    fn remove(&mut self, key: &str);
}

impl Clone for Box<dyn Listed> {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}

/// One kind's objects of an account, by key, with the provider's notes, the objects that failed
/// to read, and the keys another locket's objects take.
#[derive(Debug, Clone)]
pub(super) struct Stored<K: Kind> {
    pub(super) held: BTreeMap<K::Key, Held<K>>,
    pub(super) notes: Vec<String>,
    pub(super) failed: BTreeMap<K::Key, Failure>,
    pub(super) foreign: BTreeMap<K::Key, String>,
}

impl<K: Kind> Listed for Stored<K> {
    fn clone_box(&self) -> Box<dyn Listed> {
        Box::new(self.clone())
    }

    fn put(&mut self, held: Box<dyn Any + Send + Sync>) {
        let held = held
            .downcast::<Held<K>>()
            .expect("an effect holds an object of its kind");
        self.held.retain(|_, object| object.id != held.id);
        self.held.insert(held.key.clone(), *held);
    }

    fn remove(&mut self, key: &str) {
        self.held.retain(|held, _| held.to_string() != key);
    }
}

/// What one account held: each kind's objects, or why the kind was not read.
#[derive(Debug, Clone, Default)]
pub(super) struct AccountHeld {
    pub(super) kinds: BTreeMap<&'static str, Result<Box<dyn Listed>, Failure>>,
}

impl AccountHeld {
    /// Returns what the account holds of `K`.
    ///
    /// # Errors
    ///
    /// Why `K` was not read: its list failed, or that of a kind it comes after.
    pub(super) fn stored<K: Kind>(&self) -> Result<&Stored<K>, Failure> {
        let listed: &dyn Any = &**(self.kinds.get(K::NAME))
            .ok_or_else(|| Failure::Unknown(format!("`{}` was not read", K::NAME)))?
            .as_ref()
            .map_err(Clone::clone)?;
        Ok((listed.downcast_ref::<Stored<K>>()).expect("a kind's objects are stored as its own"))
    }
}

/// What a call changed in what an account holds.
pub(super) enum Effect {
    /// The object, a `Held<K>`, is now held.
    Put(Box<dyn Any + Send + Sync>),
    /// The object whose key prints so is no longer held.
    Remove(String),
}

/// What each account held when it was read, or why it could not be.
#[derive(Debug, Clone, Default)]
pub(crate) struct Observed {
    pub(super) accounts: BTreeMap<&'static str, BTreeMap<String, Result<AccountHeld, Failure>>>,
}

impl Observed {
    /// Holds what `account` of `provider` held, or why it could not be read.
    pub(super) fn insert(
        &mut self,
        provider: &'static str,
        account: String,
        held: Result<AccountHeld, Failure>,
    ) {
        self.accounts
            .entry(provider)
            .or_default()
            .insert(account, held);
    }

    /// Returns what `account` of `provider` held.
    pub(super) fn account(
        &self,
        provider: &str,
        account: &str,
    ) -> Option<&Result<AccountHeld, Failure>> {
        self.accounts.get(provider)?.get(account)
    }

    /// Returns why the account of `address` holds nothing known of its kind: the account's read
    /// failed, or the kind's, or it is no account. `None` when it was read.
    pub(super) fn unread(&self, address: &Address) -> Option<Failure> {
        let account = format!("{}/{}", address.provider, address.account);
        match self.account(address.provider, &address.account) {
            Some(Ok(held)) => match held.kinds.get(address.kind) {
                Some(Err(failure)) => Some(failure.clone().context(&account)),
                _ => None,
            },
            Some(Err(failure)) => Some(failure.clone().context(&account)),
            None => Some(Failure::Refused(format!(
                "waits on `{address}`, of `{account}`, which is no account"
            ))),
        }
    }

    /// Makes the change `effect` of the object at `address`.
    pub(super) fn apply(&mut self, address: &Address, effect: Effect) {
        let held = self
            .accounts
            .get_mut(address.provider)
            .and_then(|accounts| accounts.get_mut(&address.account));
        let Some(Ok(held)) = held else { return };
        let Some(Ok(listed)) = held.kinds.get_mut(address.kind) else {
            return;
        };
        match effect {
            Effect::Put(object) => listed.put(object),
            Effect::Remove(key) => listed.remove(&key),
        }
    }

    /// Returns the object `key` of kind `K` that `account` held, if it held one.
    #[must_use]
    pub(crate) fn get<K: Kind>(&self, account: &str, key: &K::Key) -> Option<&Held<K>> {
        self.held::<K>(account)?.get(key)
    }

    /// Returns the objects of kind `K` that `account` held, by key.
    #[must_use]
    pub(crate) fn held<K: Kind>(&self, account: &str) -> Option<&BTreeMap<K::Key, Held<K>>> {
        let held = self
            .account(<K::Provider as Provider>::NAME, account)?
            .as_ref()
            .ok()?;
        Some(&held.stored::<K>().ok()?.held)
    }
}
