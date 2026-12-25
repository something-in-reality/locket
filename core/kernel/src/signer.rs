//! `locket:key`: a component's named secrets, derived from its own seed, a child of its host's; what is
//! sealed to it; and its tokens, signed with its host's P-256 key, whose public half the declaration has.

use identity::{Claims, Kind};
use schema::{Hostname, Name, Path};
use seal::Sealed;
use wasmtime::component::{Accessor, HasData, Linker};
use wasmtime_wasi::HostWallClock;
use zeroize::Zeroizing;

use crate::Handle;
use crate::bindings::key::{derive, open as opening, token};
use crate::inner::Identity;
use crate::refused::Refused;
use crate::state::State;

/// Returns what `sealed` holds to `component` of the host `identity`, or to the host itself where that is
/// `None`.
pub(crate) fn open(
    identity: &Identity,
    component: Option<&Name>,
    sealed: Vec<u8>,
) -> Result<Zeroizing<Vec<u8>>, seal::Error> {
    let caller = Path {
        host: identity.host().clone(),
        component: component.cloned(),
    };
    Sealed::try_from(sealed)?.open_for(identity.seed(), &caller)
}

impl Handle {
    /// Returns the component's OIDC ID token for `audience`, issued now and signed with its host's key. A
    /// locket with no relay has none, as nothing serves the keys that verify it.
    pub fn token(&self, audience: &str) -> schema::Result<String> {
        let relay = (self.common.declarations.borrow().as_ref())
            .and_then(|declaration| declaration.relay.as_ref().map(Hostname::relay));
        let issuer = identity::issuer(&relay.ok_or(Refused::Unissued)?);
        let issued = HostWallClock::now(&self.common.clock).as_secs();
        let subject = self.caller().to_string();
        let claims = Claims::new(issuer, subject, audience.to_owned(), issued);
        let key = self.common.identity.seed().p256_key();
        Ok(identity::token(&key, &claims))
    }

    fn derive(&self, name: &str, kind: Kind) -> Vec<u8> {
        let seed = self.common.identity.seed().component(self.component());
        seed.derive(name, kind).to_vec()
    }

    /// Returns the secret `name` that the declaration gives the component on this host, or `None` if it
    /// gives it none.
    pub fn secret(&self, name: String) -> schema::Result<Option<Vec<u8>>> {
        let declaration = self.common.declarations.borrow().clone();
        let declaration = declaration.ok_or(Refused::Undeclared)?;
        let component = declaration.components.get(self.component());
        let sealed = component
            .and_then(|component| component.sealed.get(&name))
            .and_then(|item| item.0.get(self.host()));
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let opened = open(
            &self.common.identity,
            Some(self.component()),
            sealed.clone(),
        );
        let opened = opened.map_err(|source| Refused::Secret { name, source })?;
        Ok(Some(opened.to_vec()))
    }

    fn open(&self, sealed: Vec<u8>) -> schema::Result<Vec<u8>> {
        let opened = open(&self.common.identity, Some(self.component()), sealed);
        Ok(opened.map_err(Refused::Sealed)?.to_vec())
    }
}

pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    derive::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.handle)?;
    opening::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.handle)?;
    token::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.handle)
}

struct Served;

impl HasData for Served {
    type Data<'a> = &'a mut Handle;
}

type Answer<T> = wasmtime::Result<schema::Result<T>>;

impl derive::Host for &mut Handle {}

impl<T> derive::HostWithStore<T> for Served {
    async fn derive(
        accessor: &Accessor<T, Self>,
        name: String,
        kind: derive::Kind,
    ) -> Answer<Vec<u8>> {
        let kind = match kind {
            derive::Kind::Ed25519 => Kind::Ed25519,
            derive::Kind::P256 => Kind::P256,
            derive::Kind::Password => Kind::Password,
        };
        Ok(Ok(
            accessor.with(|mut access| access.get().derive(&name, kind))
        ))
    }
}

impl opening::Host for &mut Handle {}

impl<T> opening::HostWithStore<T> for Served {
    async fn secret(accessor: &Accessor<T, Self>, name: String) -> Answer<Option<Vec<u8>>> {
        Ok(accessor.with(|mut access| access.get().secret(name)))
    }

    async fn open(accessor: &Accessor<T, Self>, sealed: Vec<u8>) -> Answer<Vec<u8>> {
        Ok(accessor.with(|mut access| access.get().open(sealed)))
    }
}

impl token::Host for &mut Handle {}

impl<T> token::HostWithStore<T> for Served {
    async fn token(accessor: &Accessor<T, Self>, audience: String) -> Answer<String> {
        Ok(accessor.with(|mut access| access.get().token(&audience)))
    }
}
