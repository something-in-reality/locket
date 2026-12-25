//! [`Keys`]: what the locket's key alone makes of a declaration.
//!
//! A machine that deploys need not have the locket's key: what the key made for the declaration that
//! runs, a later one has the same. So the key is needed only for a host that is new, for a host that
//! is newly given another's credential, or for what the release that made the declaration did not know.

use identity::{Id, Root, Seed};
use schema::declaration::{self, Declaration};
use schema::nix::{PublicKey, SIGNER};
use schema::{Name, Path};
use seal::{Recipients, recipient};

use crate::{Error, Locket};

/// What makes the keys of a declaration: the locket's key, or the declaration that runs.
pub(crate) struct Keys<'a> {
    pub(crate) locket: &'a Locket,
    pub(crate) root: Option<&'a Seed<Root>>,
    pub(crate) before: Option<&'a Declaration>,
}

#[derive(Debug, Clone)]
pub(crate) struct HostKeys {
    pub(crate) id: Id<identity::Host>,
    pub(crate) recipient: String,
    pub(crate) tokens: String,
}

impl Keys<'_> {
    fn root(&self, what: impl FnOnce() -> String) -> Result<&Seed<Root>, Error> {
        self.root.ok_or_else(|| Error::Keyless(what()))
    }

    /// Returns the recipient of the locket's key.
    pub(crate) fn recipient(&self) -> Result<String, Error> {
        let before = self.before.map(|before| &before.recipient);
        if let Some(before) = before.filter(|before| !before.is_empty()) {
            return Ok(before.clone());
        }
        let root = self.root(|| "the locket is new".to_owned())?;
        Ok(recipient(&root.child(&self.locket.name)).to_string())
    }

    pub(crate) fn host(&self, name: &Name) -> Result<HostKeys, Error> {
        let before = self.before.and_then(|before| before.hosts.get(name));
        let whole =
            |host: &&declaration::Host| !host.recipient.is_empty() && !host.tokens.is_empty();
        if let Some(host) = before.filter(whole) {
            return Ok(HostKeys {
                id: host.id,
                recipient: host.recipient.clone(),
                tokens: host.tokens.clone(),
            });
        }
        let root = self.root(|| match before {
            None => format!("host `{name}` is new"),
            Some(_) => format!("host `{name}` lacks a key"),
        })?;
        let host = root.child(&self.locket.name).child(name);
        Ok(HostKeys {
            id: host.id(),
            recipient: recipient(&host).to_string(),
            tokens: identity::jwk(&host.p256_key()),
        })
    }

    /// Returns the credential of `host`, sealed to `controller` on the host `on`.
    pub(crate) fn credential(
        &self,
        host: &Name,
        controller: &Name,
        on: &Name,
    ) -> Result<Vec<u8>, Error> {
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
        let locket = root.child(&self.locket.name);
        let recipients = Recipients {
            hosts: [(on.clone(), recipient(&locket.child(on)))].into(),
            locket: recipient(&locket),
        };
        let reader = Path {
            host: on.clone(),
            component: Some(controller.clone()),
        };
        let credential = self.locket.credential(root, host).to_bytes();
        let sealed = recipients.seal(&credential, &[reader].into());
        let sealed = sealed.expect("the one reader has a recipient");
        Ok(sealed.as_bytes().to_vec())
    }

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
