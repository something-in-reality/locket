//! `locket:identity`: each component's tokens, signed by the P-256 key of its principal, and its
//! keys and signatures by name, each a P-256 key its seed derives by the name under a context of
//! its own, so no name gives the tokens' key ([`Signer`]); and `object`'s tokens for its
//! exchange ([`Objects`]).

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

/// The seed a component's named keys derive from: its own on a host, and the locket's on the
/// operator's kernel, whose components act as the operator.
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

/// What a principal signs with, and states of itself: the P-256 key of its tokens, the seed of
/// its named keys, its tokens' issuer, its principal as their subject, and the audiences it may
/// ask tokens for.
pub(crate) struct Signer {
    key: Arc<SigningKey>,
    named: Arc<Named>,
    /// The locket's relay as [`identity::issuer`] states it; `None` where the host's credential
    /// names no relay, and on the operator's kernel, which issues no token.
    issuer: Option<String>,
    subject: String,
    /// The audiences its grant names; `None` for any.
    audiences: Option<Vec<String>>,
    /// The kernel's clock, whose wall time a token is issued at.
    clock: Clock,
}

impl Signer {
    /// Returns the signer of the component `name` of `inner`, which asks tokens for `audiences`
    /// alone where named.
    pub(crate) fn new(inner: &Inner, name: &Name, audiences: Option<Vec<String>>) -> Signer {
        Signer {
            audiences,
            ..Signer::of(&inner.identity, name, inner.clock.clone())
        }
    }

    /// Returns the signer of the component `name` of the kernel `identity` is, which asks tokens
    /// for any audience, issued by `clock`'s wall time.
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

    /// Returns its OIDC ID token for `audience`, issued now.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where it has no issuer: the locket states no relay.
    pub(crate) fn token(&self, audience: &str) -> schema::Result<String> {
        let unissued = || Error::Reject("the locket states no relay to issue tokens".into());
        let issuer = self.issuer.clone().ok_or_else(unissued)?;
        let issued = HostWallClock::now(&self.clock).as_secs();
        let claims = Claims::new(issuer, self.subject.clone(), audience.to_owned(), issued);
        Ok(identity::token(&self.key, &claims))
    }
}

/// Defines `locket:identity/identity` in `linker`, over each importer's [`Signer`].
///
/// # Errors
///
/// Returns wasmtime's error where the interface is defined already.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    served::add_to_linker::<State, Served>(linker, |state: &mut State| &state.identity)
}

/// `locket:identity/identity` as bindgen links it: over the importer's [`Signer`].
struct Served;

impl HasData for Served {
    type Data<'a> = &'a Signer;
}

impl served::Host for &Signer {}

/// What a function of `locket:identity` answers.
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
                let refused = format!("audience `{audience}` is not granted");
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

/// The kernel as `object` reaches it: a request to `object` of another host, `object`'s own
/// tokens, and the kernel's sender to the internet.
pub(crate) struct Objects {
    /// The kernel, once it is made.
    pub(crate) inner: Arc<OnceLock<Weak<Inner>>>,
    pub(crate) signer: Signer,
    pub(crate) internet: web::Internet,
}

impl object::Kernel for Objects {
    fn now(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(HostMonotonicClock::now(&self.signer.clock))
    }

    fn send(
        &self,
        request: web::HttpRequest,
    ) -> BoxFuture<'static, Result<web::HttpResponse, wasmtime_wasi_http::Error>> {
        let internet = self.internet.clone();
        Box::pin(async move { web::send(&internet, request).await })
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
            let inner = inner.ok_or_else(|| Error::Retry("the kernel stopped".into()))?;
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
