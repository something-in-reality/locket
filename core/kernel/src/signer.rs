//! `locket:key`: a component's named secrets, derived from its own seed, a child of its host's; its
//! tokens, signed with its host's P-256 key, whose public half the declaration has; and its sealed
//! items.

use std::sync::{Arc, Weak};

use identity::{Claims, Component, Kind, Seed};
use schema::declaration::Declaration;
use schema::{Hostname, Name};
use tokio::sync::watch;
use wasmtime::component::{Accessor, HasData, Linker};
use wasmtime_wasi::HostWallClock;

use crate::bindings::key::{derive, open, token};
use crate::clock::Clock;
use crate::inner::{Identity, Inner};
use crate::refused::Refused;
use crate::state::State;

/// What issues a component's OIDC ID tokens, signed with its host's key.
pub(crate) struct Tokens {
    key: p256::ecdsa::SigningKey,
    /// Those that the kernel runs, whose relay is the issuer.
    declarations: watch::Receiver<Option<Arc<Declaration>>>,
    subject: String,
    clock: Clock,
}

impl Tokens {
    pub(crate) fn of(
        identity: &Identity,
        clock: &Clock,
        declarations: watch::Receiver<Option<Arc<Declaration>>>,
        component: &Name,
    ) -> Tokens {
        Tokens {
            key: identity.seed().p256_key(),
            declarations,
            subject: identity.caller(component).to_string(),
            clock: clock.clone(),
        }
    }

    /// Returns the component's token for `audience`, issued now.
    pub(crate) fn token(&self, audience: &str) -> schema::Result<String> {
        let relay = (self.declarations.borrow().as_ref())
            .and_then(|declaration| declaration.relay.as_ref().map(Hostname::relay));
        let issuer = identity::issuer(&relay.ok_or(Refused::Unissued)?);
        let issued = HostWallClock::now(&self.clock).as_secs();
        let claims = Claims::new(issuer, self.subject.clone(), audience.to_owned(), issued);
        Ok(identity::token(&self.key, &claims))
    }
}

pub(crate) struct Signer {
    seed: Arc<Seed<Component>>,
    tokens: Tokens,
    kernel: Weak<Inner>,
    component: Name,
}

impl Signer {
    pub(crate) fn of(inner: &Arc<Inner>, name: &Name) -> Signer {
        let identity = &inner.identity;
        Signer {
            seed: Arc::new(identity.seed().component(name)),
            tokens: Tokens::of(identity, &inner.clock, inner.watch_declaration(), name),
            kernel: Arc::downgrade(inner),
            component: name.clone(),
        }
    }

    /// Returns the item `item` that the declaration gives the component on this host, opened, or
    /// `None` if it gives it none.
    pub(crate) fn open(&self, item: &str) -> schema::Result<Option<Vec<u8>>> {
        let kernel = self.kernel.upgrade().ok_or(Refused::Stopped)?;
        let declaration = kernel.declared()?;
        let host = kernel.identity.host();
        let secret = (declaration.components.get(&self.component))
            .and_then(|component| component.sealed.get(item))
            .and_then(|item| item.0.get(host));
        let (Some(secret), Some(declared)) = (secret, declaration.hosts.get(host)) else {
            return Ok(None);
        };
        let opened = secret.open(kernel.identity.seed(), &declared.key, &self.component, item);
        let opened = opened.map_err(|source| Refused::Sealed {
            item: item.to_owned(),
            source,
        })?;
        Ok(Some(opened.to_vec()))
    }
}

pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    derive::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.signer)?;
    open::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.signer)?;
    token::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.signer)
}

struct Served;

impl HasData for Served {
    type Data<'a> = &'a mut Signer;
}

type Answer<T> = wasmtime::Result<schema::Result<T>>;

impl derive::Host for &mut Signer {}

impl<T> derive::HostWithStore<T> for Served {
    async fn derive(
        accessor: &Accessor<T, Self>,
        name: String,
        kind: derive::Kind,
    ) -> Answer<Vec<u8>> {
        let seed = accessor.with(|mut access| Arc::clone(&access.get().seed));
        let kind = match kind {
            derive::Kind::Ed25519 => Kind::Ed25519,
            derive::Kind::P256 => Kind::P256,
            derive::Kind::Password => Kind::Password,
        };
        Ok(Ok(seed.derive(&name, kind).to_vec()))
    }
}

impl open::Host for &mut Signer {}

impl<T> open::HostWithStore<T> for Served {
    async fn open(accessor: &Accessor<T, Self>, name: String) -> Answer<Option<Vec<u8>>> {
        Ok(accessor.with(|mut access| access.get().open(&name)))
    }
}

impl token::Host for &mut Signer {}

impl<T> token::HostWithStore<T> for Served {
    async fn token(accessor: &Accessor<T, Self>, audience: String) -> Answer<String> {
        Ok(accessor.with(|mut access| access.get().tokens.token(&audience)))
    }
}
