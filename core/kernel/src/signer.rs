//! `locket:key`: a component's named secrets, derived from its own seed, a child of its host's, and what is
//! sealed to it.

use identity::Kind;
use schema::{Name, Path};
use seal::Sealed;
use wasmtime::component::{Accessor, HasData, Linker};
use zeroize::Zeroizing;

use crate::Handle;
use crate::bindings::key::{derive, open as opening};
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
        let opened = opened.map_err(|source| Refused::Secret {
            name: name.clone(),
            source,
        })?;
        let secret = opened.to_vec();
        self.common.opened.keep(self.component(), name, opened);
        Ok(Some(secret))
    }

    fn open(&self, sealed: Vec<u8>) -> schema::Result<Vec<u8>> {
        let opened = open(&self.common.identity, Some(self.component()), sealed);
        Ok(opened.map_err(Refused::Sealed)?.to_vec())
    }
}

pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    derive::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.handle)?;
    opening::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.handle)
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
