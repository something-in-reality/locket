//! [`Keys`]: what the locket's key alone makes of a declaration.
//!
//! A machine that deploys need not have the locket's key: what the key made for the declaration that
//! runs, a later one has the same. So the key is needed only for a host that is new, or for a host that
//! is newly given another's credential.

use identity::{Format as _, Id, Root, Seed};
use schema::Name;
use schema::declaration::{self, Declaration, Item, Secret};
use schema::nix::{PublicKey, SIGNER};

use crate::{Error, Locket};

/// What makes the keys of a declaration: the locket's key, or the declaration that runs.
pub(crate) struct Keys<'a> {
    pub(crate) locket: &'a Locket,
    /// The locket's key, where the machine has it.
    pub(crate) root: Option<&'a Seed<Root>>,
    /// The declaration that runs.
    pub(crate) before: Option<&'a Declaration>,
}

/// What a declaration says of a host's keys.
#[derive(Debug, Clone)]
pub(crate) struct HostKeys {
    /// [`declaration::Host::id`].
    pub(crate) id: Id<identity::Host>,
    /// [`declaration::Host::key`].
    pub(crate) key: Vec<u8>,
    /// [`declaration::Host::tokens`].
    pub(crate) tokens: String,
}

impl Keys<'_> {
    /// Returns the seed of the locket.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Keyless`], for `what`, if the machine does not have the locket's key.
    fn root(&self, what: impl FnOnce() -> String) -> Result<&Seed<Root>, Error> {
        self.root.ok_or_else(|| Error::Keyless(what()))
    }

    /// Returns the keys of the host `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Keyless`] for a new host, without the locket's key.
    pub(crate) fn host(&self, name: &Name) -> Result<HostKeys, Error> {
        if let Some(host) = self.before.and_then(|before| before.hosts.get(name)) {
            return Ok(HostKeys {
                id: host.id,
                key: host.key.clone(),
                tokens: host.tokens.clone(),
            });
        }
        let root = self.root(|| format!("host `{name}` is new"))?;
        let host = root.child(&self.locket.name).child(name);
        Ok(HostKeys {
            id: host.id(),
            key: root.files_key().share(&host).encode(),
            tokens: identity::jwk(&host.p256_key()),
        })
    }

    /// Returns the credential of `host` as the item [`declaration::credential`] of `controller`,
    /// the component that makes its machine, on the host `on`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Keyless`] if the running declaration has none for `on`, without the locket's
    /// key.
    pub(crate) fn credential(
        &self,
        host: &Name,
        controller: &Name,
        on: &Name,
    ) -> Result<Secret, Error> {
        let item = declaration::credential(host);
        let before = self
            .before
            .and_then(|before| before.components.get(controller));
        let before = before.and_then(|controller| controller.sealed.get(&item)?.0.get(on));
        if let Some(before) = before {
            return Ok(before.clone());
        }
        let root =
            self.root(|| format!("`{controller}` on {on} is to make the machine of `{host}`"))?;
        let credential = self.locket.credential(root, host).to_bytes();
        let on = root.child(&self.locket.name).child(on);
        Ok(Secret::Sealed(Item::seal(
            &on,
            controller,
            &item,
            &credential,
        )))
    }

    /// Returns the public key of what the component `component` of the builder `host` signs, named
    /// `<locket>-<host>`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Keyless`] if the builder is another than the running declaration's, without the
    /// locket's key.
    pub(crate) fn builder(&self, host: &Name, component: &Name) -> Result<PublicKey, Error> {
        let before = self.before.map(|before| &before.builder);
        if let Some(before) = before.filter(|before| before.host == *host) {
            return Ok(before.key.clone());
        }
        let root = self.root(|| format!("`{host}` is a new builder"))?;
        let seed = root.child(&self.locket.name).child(host);
        let secret = seed.component(component).named_ed25519_key(SIGNER);
        Ok(PublicKey::of(
            format!("{}-{host}", self.locket.name),
            &secret,
        ))
    }
}
