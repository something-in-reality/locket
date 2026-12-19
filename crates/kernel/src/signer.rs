//! `locket:kernel/identity`: each component's tokens, signed with the P-256 key of its principal, and
//! its named keys and signatures ([`Signer`]). Each key is derived from the component's seed, a
//! child of the seed of its kernel's site: its host, or the operator's site. Each named key is a
//! P-256 key derived from the seed and the name under a separate context, so no name yields the
//! tokens' key. A key for a purpose ([`identity::Purpose`]) is derived from the same seed under
//! the purpose's context, and is the one key a component receives. An item the declaration seals
//! to the component at the kernel's site is opened with the site's seed ([`Signer::open`]).

use std::sync::{Arc, Weak};

use identity::{Claims, Component, Purpose, Seed};
use schema::declaration::Item;
use schema::{Error, Name, Report};
use wasmtime::component::{Accessor, HasData, Linker};
use wasmtime_wasi::HostWallClock;

use crate::bindings::identity as served;
use crate::clock::Clock;
use crate::inner::Inner;
use crate::state::State;

/// The keys and claims a component signs with: its seed, from which the P-256 key for its tokens
/// and its named keys are derived; the tokens' issuer; and its principal as the tokens' subject.
/// A token may name any audience; the service that accepts it decides what its subject reaches.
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
        let identity = &inner.identity;
        let seed = identity.seed().component(name);
        Signer {
            key: Arc::new(seed.p256_key()),
            seed: Arc::new(seed),
            issuer: identity.relay().map(::identity::issuer),
            subject: identity.principal(name).to_string(),
            clock: inner.clock.clone(),
            kernel: Arc::downgrade(inner),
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
        let stopped = || Error::Retry("the kernel has stopped".into());
        let kernel = self.kernel.upgrade().ok_or_else(stopped)?;
        let undeclared = || Error::Retry("no declaration".into());
        let declaration = kernel.declaration().ok_or_else(undeclared)?;
        let site = kernel.identity.site();
        let sealed = (declaration.components.get(&self.component))
            .and_then(|component| component.sealed.get(item))
            .and_then(|sealed| sealed.0.get(site.name()));
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let opened = Item::open(kernel.identity.seed(), &self.component, item, sealed);
        let opened = opened.map_err(|error| {
            let error = Report::new(&error);
            Error::Reject(format!("failed to open item `{item}`: {error}"))
        })?;
        Ok(Some(opened.to_vec()))
    }

    /// Returns the principal's OIDC ID token for `audience`, issued now.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if there is no issuer because the locket configures no relay.
    pub(crate) fn token(&self, audience: &str) -> schema::Result<String> {
        let unissued = || Error::Reject("no `relay` configured to issue tokens".into());
        let issuer = self.issuer.clone().ok_or_else(unissued)?;
        let issued = HostWallClock::now(&self.clock).as_secs();
        let claims = Claims::new(issuer, self.subject.clone(), audience.to_owned(), issued);
        Ok(identity::token(&self.key, &claims))
    }
}

/// Defines `locket:kernel/identity` in `linker`, backed by each importer's [`Signer`].
///
/// # Errors
///
/// Returns wasmtime's error if the interface is already defined.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    served::add_to_linker::<State, Served>(linker, |state: &mut State| &state.identity)
}

/// `locket:kernel/identity` as linked by bindgen, backed by the importer's [`Signer`].
struct Served;

impl HasData for Served {
    type Data<'a> = &'a Signer;
}

impl served::Host for &Signer {}

/// The return type of a function of `locket:kernel/identity`.
type Answer<T> = wasmtime::Result<schema::Result<T>>;

impl<T> served::HostWithStore<T> for Served {
    async fn key(accessor: &Accessor<T, Self>, name: String) -> Answer<String> {
        let seed = accessor.with(|mut access| Arc::clone(&access.get().seed));
        Ok(Ok(identity::jwk(&seed.named_p256_key(&name))))
    }

    async fn token(accessor: &Accessor<T, Self>, audience: String) -> Answer<String> {
        Ok(accessor.with(|mut access| access.get().token(&audience)))
    }

    async fn sign(accessor: &Accessor<T, Self>, name: String, data: Vec<u8>) -> Answer<Vec<u8>> {
        let seed = accessor.with(|mut access| Arc::clone(&access.get().seed));
        Ok(Ok(
            identity::sign(&seed.named_p256_key(&name), &data).to_vec()
        ))
    }

    async fn derive(accessor: &Accessor<T, Self>, purpose: served::Purpose) -> Answer<Vec<u8>> {
        let seed = accessor.with(|mut access| Arc::clone(&access.get().seed));
        let purpose = match purpose {
            served::Purpose::NixCache => Purpose::NixCache,
            served::Purpose::Egress(unit) => match unit.parse() {
                Ok(unit) => Purpose::Egress(unit),
                Err(error) => return Ok(Err(Error::from(error))),
            },
            served::Purpose::SshHost => Purpose::SshHost,
        };
        Ok(Ok(seed.derive(purpose).to_vec()))
    }

    async fn open(accessor: &Accessor<T, Self>, name: String) -> Answer<Option<Vec<u8>>> {
        Ok(accessor.with(|mut access| access.get().open(&name)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use identity::{EndpointId, RelayUrl};
    use schema::test::{LOCKET, root};
    use schema::{OPERATOR, Placement, Principal, Site, native};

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

    /// A component the command runs.
    const PROVIDER: Name = Name::from_static("cloudflare");

    /// Starts the operator's kernel of the canonical locket, with the relay `relay`, in
    /// `directory`, and returns it.
    async fn operators(relay: &RelayUrl, directory: &tempfile::TempDir) -> Kernel {
        let locket = root(0).child(&LOCKET);
        let network = net::Network::new(0);
        let endpoint = network.endpoint(EndpointId::from(locket.id()), BTreeSet::new());
        let directories = Directories {
            root: directory.path().join("root"),
            state: directory.path().join("state"),
        };
        let relay = Some(relay.clone());
        Kernel::operator(
            LOCKET,
            locket,
            relay,
            BTreeMap::new(),
            endpoint,
            directories,
        )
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
        let kernels = kernel
            .inner
            .identity
            .principal(&Name::from_static(native::KERNEL));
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
        let named = |seed: &Seed<Component>| identity::jwk(&seed.named_p256_key("signing"));
        assert_eq!(named(&signer.seed), named(&seed));
        let derived = signer.seed.derive(Purpose::NixCache);
        assert_eq!(*derived, *seed.derive(Purpose::NixCache));
    }
}
