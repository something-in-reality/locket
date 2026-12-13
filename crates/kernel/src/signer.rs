//! `locket:identity`: each component's tokens, signed with the P-256 key of its principal, and
//! its named keys and signatures ([`Signer`]). Each named key is a P-256 key derived from the
//! component's seed and the name under a separate context, so no name yields the tokens' key.
//! Also `object`'s tokens for its exchange ([`Objects`]).

use std::sync::{Arc, OnceLock, Weak};

use futures::future::BoxFuture;
use identity::{Claims, Component, Locket, Seed};
use net::Message;
use p256::ecdsa::SigningKey;
use schema::{Error, Name, native};
use wasmtime::component::{Accessor, HasData, Linker};
use wasmtime_wasi::{HostMonotonicClock, HostWallClock};

use crate::bindings::component::types::Error as Failed;
use crate::bindings::identity::identity as served;
use crate::clock::Clock;
use crate::inner::{Identity, Inner};
use crate::state::State;
use crate::web;
use crate::wire::Head;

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
}

/// The keys and claims a principal signs with: the P-256 key for its tokens, the seed of its
/// named keys, the tokens' issuer, the principal as the tokens' subject, and the audiences it may
/// request tokens for.
pub(crate) struct Signer {
    key: Arc<SigningKey>,
    named: Arc<Named>,
    /// The locket's relay as formatted by [`identity::issuer`]. `None` if the host's credential
    /// configures no relay, and on the operator's kernel, which issues no tokens.
    issuer: Option<String>,
    subject: String,
    /// The audiences listed in the component's grant, or `None` for any audience.
    audiences: Option<Vec<String>>,
    /// The kernel's clock, whose wall time is a token's issue time.
    clock: Clock,
}

impl Signer {
    /// Returns the signer of the component `name` of `inner`, which may request tokens only for
    /// `audiences` if it is `Some`.
    pub(crate) fn new(inner: &Inner, name: &Name, audiences: Option<Vec<String>>) -> Signer {
        Signer {
            audiences,
            ..Signer::of(&inner.identity, name, inner.clock.clone())
        }
    }

    /// Returns the signer of the component `name` on the kernel identified by `identity`, which
    /// may request tokens for any audience, issued at `clock`'s wall time.
    pub(crate) fn of(identity: &Identity, name: &Name, clock: Clock) -> Signer {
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
            audiences: None,
            clock,
        }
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

/// Defines `locket:identity/identity` in `linker`, backed by each importer's [`Signer`].
///
/// # Errors
///
/// Returns wasmtime's error if the interface is already defined.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    served::add_to_linker::<State, Served>(linker, |state: &mut State| &state.identity)
}

/// `locket:identity/identity` as linked by bindgen, backed by the importer's [`Signer`].
struct Served;

impl HasData for Served {
    type Data<'a> = &'a Signer;
}

impl served::Host for &Signer {}

/// The return type of a function of `locket:identity`.
type Answer<T> = wasmtime::Result<Result<T, Failed>>;

impl<T> served::HostWithStore<T> for Served {
    async fn key(accessor: &Accessor<T, Self>, name: String) -> Answer<String> {
        let named = accessor.with(|mut access| Arc::clone(&access.get().named));
        Ok(Ok(identity::jwk(&named.key(&name))))
    }

    async fn token(accessor: &Accessor<T, Self>, audience: String) -> Answer<String> {
        accessor.with(|mut access| {
            let signer = access.get();
            let granted = signer
                .audiences
                .as_ref()
                .is_none_or(|granted| granted.contains(&audience));
            if !granted {
                let refused = format!("permission denied: audience `{audience}` is not granted");
                return Ok(Err(Failed::from(Error::Reject(refused))));
            }
            Ok(signer.token(&audience).map_err(Failed::from))
        })
    }

    async fn sign(accessor: &Accessor<T, Self>, name: String, data: Vec<u8>) -> Answer<Vec<u8>> {
        let named = accessor.with(|mut access| Arc::clone(&access.get().named));
        Ok(Ok(identity::sign(&named.key(&name), &data).to_vec()))
    }
}

/// The kernel functions available to `object`: requests to `object` on another host, `object`'s
/// own tokens, and requests to the internet through `edge`.
pub(crate) struct Objects {
    /// The kernel, once it is created.
    pub(crate) inner: Arc<OnceLock<Weak<Inner>>>,
    pub(crate) signer: Signer,
}

impl object::Kernel for Objects {
    fn now(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(HostMonotonicClock::now(&self.signer.clock))
    }

    fn send(
        &self,
        request: web::HttpRequest,
    ) -> BoxFuture<'static, Result<web::HttpResponse, wasmtime_wasi_http::Error>> {
        let inner = self.inner.get().and_then(Weak::upgrade);
        Box::pin(async move {
            let inner = inner.ok_or(wasmtime_wasi_http::Error::DestinationUnavailable)?;
            inner.fetch(request).await
        })
    }

    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let inner = self.inner.get().and_then(Weak::upgrade);
        let host = host.clone();
        Box::pin(async move {
            let inner = inner.ok_or_else(|| Error::Retry("kernel stopped".into()))?;
            let object = Name::from_static(native::OBJECT);
            let head = Head {
                sender: object.clone(),
                target: object,
                interface: schema::object::INTERFACE.to_owned(),
                function: function.to_owned(),
            };
            inner.send(head, Some(&host), message).await
        })
    }

    fn token(&self, audience: &str) -> schema::Result<String> {
        self.signer.token(audience)
    }
}
