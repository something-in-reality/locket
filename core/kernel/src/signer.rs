//! `locket:key`: each component's tokens, signed with its host's P-256 key ([`Signer`]), whose public
//! half the declaration has. A secret of a name ([`Seed::derive`]) is derived from the component's
//! seed, a child of its host's, and is all of it a component receives. The host opens each item that
//! the declaration gives the component there ([`Signer::open`]).

use std::sync::{Arc, Weak};

use identity::{Claims, Component, Kind, Seed};
use schema::Name;
use wasmtime::component::{Accessor, HasData, Linker};
use wasmtime_wasi::HostWallClock;

use crate::bindings::key::{derive, open, token};
use crate::clock::Clock;
use crate::inner::Inner;
use crate::refused::Refused;
use crate::state::State;

/// The keys and claims of a component: its host's key, which signs its tokens; its own seed, from
/// which its named secrets are derived; the tokens' issuer; and the component, as a caller is written,
/// which is the tokens' subject. The service that accepts a token decides what its subject reaches.
/// It also opens the items that the declaration gives the component on its host.
pub(crate) struct Signer {
    key: Arc<p256::ecdsa::SigningKey>,
    seed: Arc<Seed<Component>>,
    /// The locket's relay as formatted by [`identity::issuer`]. `None` if the locket configures
    /// no relay.
    issuer: Option<String>,
    subject: String,
    /// The kernel's clock, whose wall time is a token's issue time.
    clock: Clock,
    /// The kernel, whose declaration and host's seed open an item.
    kernel: Weak<Inner>,
    /// The component's name, by which the declaration gives it items.
    component: Name,
}

impl Signer {
    /// Returns the signer of the component `name` on the kernel `inner`, whose tokens are issued
    /// at the kernel's wall time.
    pub(crate) fn of(inner: &Arc<Inner>, name: &Name) -> Signer {
        let identity = &inner.identity;
        Signer {
            key: Arc::new(identity.seed().p256_key()),
            seed: Arc::new(identity.seed().component(name)),
            issuer: identity.relay().map(::identity::issuer),
            subject: identity.caller(name).to_string(),
            clock: inner.clock.clone(),
            kernel: Arc::downgrade(inner),
            component: name.clone(),
        }
    }

    /// Returns the item `item` that the kernel's declaration gives the component on the kernel's host,
    /// opened, or `None` if it gives it no item of that name there.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while the kernel has no declaration or has stopped, and
    /// [`Error::Reject`] if the item does not open.
    pub(crate) fn open(&self, item: &str) -> schema::Result<Option<Vec<u8>>> {
        let kernel = self.kernel.upgrade().ok_or(Refused::Stopped)?;
        let declaration = kernel.declaration().ok_or(Refused::Undeclared)?;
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

    /// Returns the component's OIDC ID token for `audience`, issued now.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if there is no issuer because the locket configures no relay.
    pub(crate) fn token(&self, audience: &str) -> schema::Result<String> {
        let issuer = self.issuer.clone().ok_or(Refused::Unissued)?;
        let issued = HostWallClock::now(&self.clock).as_secs();
        let claims = Claims::new(issuer, self.subject.clone(), audience.to_owned(), issued);
        Ok(identity::token(&self.key, &claims))
    }
}

/// Defines the interfaces of `locket:key` in `linker`, backed by each importer's [`Signer`].
///
/// # Errors
///
/// Returns wasmtime's error if one is already defined.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    derive::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.signer)?;
    open::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.signer)?;
    token::add_to_linker::<State, Served>(linker, |state: &mut State| &mut state.signer)
}

/// `locket:key` as linked by bindgen, backed by the importer's [`Signer`].
struct Served;

impl HasData for Served {
    type Data<'a> = &'a mut Signer;
}

/// The return type of a function of `locket:key`.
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
        Ok(accessor.with(|mut access| access.get().token(&audience)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use identity::{Credential, EndpointId, Names, RelayUrl};
    use schema::test::{CLOUD, LOCKET, root};

    use super::*;
    use crate::{Directories, Kernel};

    /// The wall clock of the kernels of these tests: a fixed time, in seconds since the epoch.
    struct Fixed;

    /// The time [`Fixed`] reads.
    const NOW: u64 = 1_800_000_000;

    impl HostWallClock for Fixed {
        fn resolution(&self) -> Duration {
            Duration::from_secs(1)
        }

        fn now(&self) -> Duration {
            Duration::from_secs(NOW)
        }
    }

    /// A component.
    const PROVIDER: Name = Name::from_static("cloudflare");

    #[tokio::test(start_paused = true)]
    async fn a_components_token_is_signed_by_its_host_and_its_secrets_are_of_its_own_seed() {
        let directory = tempfile::tempdir().expect("a directory");
        let relay: RelayUrl = "https://relay.example.org".parse().expect("a relay");
        let names = Names {
            locket: LOCKET,
            host: CLOUD,
        };
        let credential = Credential::new(&root(0), names, Some(relay.clone()));
        let endpoint = EndpointId::from(credential.seed().id());
        let endpoint = net::Network::new(0).endpoint(endpoint, BTreeSet::new());
        let directories = Directories {
            root: directory.path().join("root"),
            state: directory.path().join("state"),
        };
        let kernel = Kernel::host(credential, endpoint, directories).clock(Fixed);
        let kernel = kernel.start().await.expect("the kernel starts");
        let signer = Signer::of(&kernel.inner, &PROVIDER);
        let host = root(0).child(&LOCKET).child(&CLOUD);
        let claims = Claims::new(
            identity::issuer(&relay),
            "component:cloudflare@cloud".to_owned(),
            "https://example.org".to_owned(),
            NOW,
        );
        let issued = signer.token("https://example.org");
        assert_eq!(issued, Ok(identity::token(&host.p256_key(), &claims)));
        let derived = signer.seed.derive("named", Kind::Ed25519);
        let expected = host.component(&PROVIDER).derive("named", Kind::Ed25519);
        assert_eq!(*derived, *expected);
    }
}
