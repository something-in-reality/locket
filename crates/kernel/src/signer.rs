//! `locket:kernel/identity`: each component's tokens, signed with the P-256 key of its principal, and
//! its named keys and signatures ([`Signer`]). Each named key is a P-256 key derived from the
//! component's seed and the name under a separate context, so no name yields the tokens' key. A
//! key for a purpose ([`identity::Purpose`]) is derived from the same seed under the purpose's
//! context, and is the one key a component receives. An item the declaration seals to the
//! component on the kernel's host is opened with the host's seed ([`Signer::open`]).

use std::sync::{Arc, Weak};

use identity::{Claims, Component, Locket, Purpose, Seed};
use p256::ecdsa::SigningKey;
use schema::declaration::Item;
use schema::{Error, Name, Report};
use wasmtime::component::{Accessor, HasData, Linker};
use wasmtime_wasi::HostWallClock;

use crate::bindings::identity as served;
use crate::clock::Clock;
use crate::inner::{Identity, Inner};
use crate::state::State;

/// The seed a component's named keys are derived from: the component's own seed on a host, and
/// the locket's seed on the operator's kernel, whose components act as the operator.
enum Named {
    Component(Seed<Component>),
    Operator(Arc<Seed<Locket>>),
}

impl Named {
    /// Returns the P-256 key named `name`.
    fn key(&self, name: &str) -> SigningKey {
        match self {
            Named::Component(seed) => seed.named_p256_key(name),
            Named::Operator(seed) => seed.named_p256_key(name),
        }
    }

    /// Returns the secret of the key for `purpose`, as `locket:kernel/identity` returns it.
    fn derive(&self, purpose: Purpose) -> Vec<u8> {
        match self {
            Named::Component(seed) => seed.derive(purpose).to_vec(),
            Named::Operator(seed) => seed.derive(purpose).to_vec(),
        }
    }
}

/// The keys and claims a principal signs with: the P-256 key for its tokens, the seed of its
/// named keys, the tokens' issuer, and the principal as the tokens' subject. A token may name any
/// audience; the service that accepts it decides what its subject reaches. It also opens the
/// items sealed to the component on its kernel's host.
pub(crate) struct Signer {
    key: Arc<SigningKey>,
    named: Arc<Named>,
    /// The locket's relay as formatted by [`identity::issuer`]. `None` if the host's credential
    /// configures no relay, and on the operator's kernel, which issues no tokens.
    issuer: Option<String>,
    subject: String,
    /// The kernel's clock, whose wall time is a token's issue time.
    pub(crate) clock: Clock,
    /// The kernel, whose declaration and host's seed open an item.
    kernel: Weak<Inner>,
    /// The component's name, under which its items are sealed.
    component: Name,
}

impl Signer {
    /// Returns the signer of the component `name` on the kernel `inner`, whose tokens are issued
    /// at the kernel's wall time.
    pub(crate) fn of(inner: &Arc<Inner>, name: &Name) -> Signer {
        let identity = &inner.identity;
        let (named, issuer) = match identity {
            Identity::Host(credential) => (
                Named::Component(credential.seed().component(name)),
                credential.relay().map(::identity::issuer),
            ),
            Identity::Operator { seed, .. } => (Named::Operator(Arc::clone(seed)), None),
        };
        Signer {
            key: Arc::new(identity.p256_key(name)),
            named: Arc::new(named),
            issuer,
            subject: identity.principal(name).to_string(),
            clock: inner.clock.clone(),
            kernel: Arc::downgrade(inner),
            component: name.clone(),
        }
    }

    /// Returns the item `item` that the kernel's declaration seals to the component on its host,
    /// opened with the host's seed, or `None` if it seals no item of that name to it there. The
    /// operator's kernel opens no item.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while the kernel has no declaration or has stopped, and
    /// [`Error::Reject`] if the item does not open under the host's seed.
    pub(crate) fn open(&self, item: &str) -> schema::Result<Option<Vec<u8>>> {
        let stopped = || Error::Retry("the kernel has stopped".into());
        let kernel = self.kernel.upgrade().ok_or_else(stopped)?;
        let Identity::Host(credential) = &kernel.identity else {
            return Ok(None);
        };
        let undeclared = || Error::Retry("no declaration".into());
        let declaration = kernel.declaration().ok_or_else(undeclared)?;
        let host = &credential.names().host;
        let sealed = (declaration.components.get(&self.component))
            .and_then(|component| component.sealed.get(item))
            .and_then(|sealed| sealed.0.get(host));
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let opened = Item::open(credential.seed(), &self.component, item, sealed);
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
        let named = accessor.with(|mut access| Arc::clone(&access.get().named));
        Ok(Ok(identity::jwk(&named.key(&name))))
    }

    async fn token(accessor: &Accessor<T, Self>, audience: String) -> Answer<String> {
        Ok(accessor.with(|mut access| access.get().token(&audience)))
    }

    async fn sign(accessor: &Accessor<T, Self>, name: String, data: Vec<u8>) -> Answer<Vec<u8>> {
        let named = accessor.with(|mut access| Arc::clone(&access.get().named));
        Ok(Ok(identity::sign(&named.key(&name), &data).to_vec()))
    }

    async fn derive(accessor: &Accessor<T, Self>, purpose: served::Purpose) -> Answer<Vec<u8>> {
        let named = accessor.with(|mut access| Arc::clone(&access.get().named));
        let purpose = match purpose {
            served::Purpose::NixCache => Purpose::NixCache,
            served::Purpose::Egress(unit) => match unit.parse() {
                Ok(unit) => Purpose::Egress(unit),
                Err(error) => return Ok(Err(Error::from(error))),
            },
            served::Purpose::SshHost => Purpose::SshHost,
        };
        Ok(Ok(named.derive(purpose)))
    }

    async fn open(accessor: &Accessor<T, Self>, name: String) -> Answer<Option<Vec<u8>>> {
        Ok(accessor.with(|mut access| access.get().open(&name)))
    }
}
