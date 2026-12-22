//! `locket:key`: each component's tokens, signed with the P-256 key of its principal ([`Signer`]).
//! Each key is derived from the component's seed, a child of the seed of its kernel's site: its
//! host, or the operator's site. A secret of a name ([`Seed::derive`]) is derived from the same
//! seed, and is all of it a component receives. An item the declaration seals to the component at
//! the kernel's site is opened with the site's seed ([`Signer::open`]).

use std::sync::{Arc, Weak};

use identity::{Claims, Component, Kind, Seed};
use schema::declaration::Item;
use schema::interface::key;
use schema::{Name, native};
use wasmtime::component::{Accessor, HasData, Linker};
use wasmtime_wasi::HostWallClock;

use crate::bindings::key::{derive, open, token};
use crate::clock::Clock;
use crate::inner::{Identity, Inner};
use crate::refused::Refused;
use crate::state::State;

/// The keys and claims a component signs with: its seed, from which the P-256 key for its tokens
/// and its named secrets are derived; the tokens' issuer; and its principal as the tokens'
/// subject.
/// The service that accepts a token decides what its subject reaches.
/// It also opens the items sealed to the component at its kernel's site.
pub(crate) struct Signer {
    key: Arc<p256::ecdsa::SigningKey>,
    seed: Arc<Seed<Component>>,
    /// The locket's relay as formatted by [`identity::issuer`]. `None` if the locket configures
    /// no relay.
    issuer: Option<String>,
    subject: String,
    /// The kernel's clock, whose wall time is a token's issue time.
    pub(crate) clock: Clock,
    /// The kernel, whose declaration and site's seed open an item.
    kernel: Weak<Inner>,
    /// The component's name, under which its items are sealed.
    component: Name,
}

impl Signer {
    /// Returns the signer of the component `name` on the kernel `inner`, whose tokens are issued
    /// at the kernel's wall time.
    pub(crate) fn of(inner: &Arc<Inner>, name: &Name) -> Signer {
        Signer::new(&inner.identity, &inner.clock, Arc::downgrade(inner), name)
    }

    /// Returns the signer of the component `name` on `kernel`, identified by `identity`, whose
    /// tokens are issued at the wall time of `clock`.
    pub(crate) fn new(
        identity: &Identity,
        clock: &Clock,
        kernel: Weak<Inner>,
        name: &Name,
    ) -> Signer {
        let seed = identity.seed().component(name);
        Signer {
            key: Arc::new(seed.p256_key()),
            seed: Arc::new(seed),
            issuer: identity.relay().map(::identity::issuer),
            subject: identity.principal(name).to_string(),
            clock: clock.clone(),
            kernel,
            component: name.clone(),
        }
    }

    /// Returns the item `item` that the kernel's declaration seals to the component at the
    /// kernel's site, opened with the site's seed, or `None` if it seals no item of that name to
    /// it there.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while the kernel has no declaration or has stopped, and
    /// [`Error::Reject`] if the item does not open under the site's seed.
    pub(crate) fn open(&self, item: &str) -> schema::Result<Option<Vec<u8>>> {
        let kernel = self.kernel.upgrade().ok_or(Refused::Stopped)?;
        let declaration = kernel.declaration().ok_or(Refused::Undeclared)?;
        let site = kernel.identity.site();
        let sealed = (declaration.components.get(&self.component))
            .and_then(|component| component.sealed.get(item))
            .and_then(|sealed| sealed.0.get(site.name()));
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let opened = Item::open(kernel.identity.seed(), &self.component, item, sealed);
        let opened = opened.map_err(|source| Refused::Sealed {
            item: item.to_owned(),
            source,
        })?;
        Ok(Some(opened.to_vec()))
    }

    /// Returns the principal's OIDC ID token for `audience`, issued now.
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
    derive::add_to_linker::<State, Served>(linker, |state: &mut State| state)?;
    open::add_to_linker::<State, Served>(linker, |state: &mut State| state)?;
    token::add_to_linker::<State, Served>(linker, |state: &mut State| state)
}

/// `locket:key` as linked by bindgen, backed by the importer's [`Signer`], for the names it is
/// connected for ([`State::admits`]).
struct Served;

impl HasData for Served {
    type Data<'a> = &'a mut State;
}

/// The return type of a function of `locket:key`.
type Answer<T> = wasmtime::Result<schema::Result<T>>;

impl derive::Host for &mut State {}

impl<T> derive::HostWithStore<T> for Served {
    async fn derive(
        accessor: &Accessor<T, Self>,
        name: String,
        kind: derive::Kind,
    ) -> Answer<Vec<u8>> {
        let seed = accessor.with(|mut access| {
            let state = access.get();
            let admitted = state.admits(&key::DERIVE, &native::KERNEL, Some(&name));
            admitted.map(|()| Arc::clone(&state.signer.seed))
        });
        let seed = match seed {
            Ok(seed) => seed,
            Err(refused) => return Ok(Err(refused)),
        };
        let kind = match kind {
            derive::Kind::Ed25519 => Kind::Ed25519,
            derive::Kind::P256 => Kind::P256,
            derive::Kind::Password => Kind::Password,
        };
        Ok(Ok(seed.derive(&name, kind).to_vec()))
    }
}

impl open::Host for &mut State {}

impl<T> open::HostWithStore<T> for Served {
    async fn open(accessor: &Accessor<T, Self>, name: String) -> Answer<Option<Vec<u8>>> {
        Ok(accessor.with(|mut access| {
            let state = access.get();
            state.admits(&key::OPEN, &native::KERNEL, Some(&name))?;
            state.signer.open(&name)
        }))
    }
}

impl token::Host for &mut State {}

impl<T> token::HostWithStore<T> for Served {
    async fn token(accessor: &Accessor<T, Self>, audience: String) -> Answer<String> {
        Ok(accessor.with(|mut access| {
            let state = access.get();
            state.admits(&key::TOKEN, &native::KERNEL, Some(&audience))?;
            state.signer.token(&audience)
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use identity::{NIX_CACHE, RelayUrl};
    use schema::test::{LOCKET, root};
    use schema::{OPERATOR, Placement, Principal, Site};

    use super::*;
    use crate::Kernel;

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

    /// A component the command runs.
    const PROVIDER: Name = Name::from_static("cloudflare");

    /// Starts the operator's kernel of the canonical locket, with the relay `relay`, in
    /// `directory`, and returns it.
    async fn operators(relay: &RelayUrl, directory: &tempfile::TempDir) -> Kernel {
        let relay = Some(relay.clone());
        crate::fixture::operator(directory.path(), relay, BTreeMap::new())
            .clock(Fixed)
            .start()
            .await
            .expect("the kernel starts")
    }

    /// Returns the locket's relay in these tests.
    fn relay() -> RelayUrl {
        "https://relay.example.org".parse().expect("a relay")
    }

    #[tokio::test(start_paused = true)]
    async fn a_component_the_command_runs_acts_at_the_operators_site() {
        let directory = tempfile::tempdir().expect("a directory");
        let kernel = operators(&relay(), &directory).await;
        let signer = Signer::of(&kernel.inner, &PROVIDER);
        let principal = Principal::Component(Placement {
            component: PROVIDER,
            site: Site::Operator,
        });
        assert_eq!(kernel.inner.identity.principal(&PROVIDER), principal);
        let kernels = kernel.inner.identity.principal(&native::KERNEL);
        assert_eq!(kernels, Principal::Operator);
        let key = root(0)
            .child(&LOCKET)
            .child(&OPERATOR)
            .component(&PROVIDER)
            .p256_key();
        let claims = Claims::new(
            identity::issuer(&relay()),
            principal.to_string(),
            "https://example.org".to_owned(),
            NOW,
        );
        let issued = signer.token("https://example.org");
        assert_eq!(issued, Ok(identity::token(&key, &claims)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_seed_of_an_operator_component_is_a_child_of_operator() {
        let directory = tempfile::tempdir().expect("a directory");
        let kernel = operators(&relay(), &directory).await;
        let signer = Signer::of(&kernel.inner, &PROVIDER);
        let locket = root(0).child(&LOCKET);
        let seed = locket.child(&OPERATOR).component(&PROVIDER);
        assert_eq!(signer.seed.id(), seed.id());
        let derived = signer.seed.derive(NIX_CACHE, Kind::Ed25519);
        assert_eq!(*derived, *seed.derive(NIX_CACHE, Kind::Ed25519));
    }
}
