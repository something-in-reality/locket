//! `locket:identity`: each component's key, tokens and signatures, which the kernel serves from
//! the P-256 key of the component's principal ([`Signer`]); and the same for `object`'s exchange
//! of its own tokens ([`Objects`]).

use std::sync::{Arc, OnceLock, Weak};

use futures::future::BoxFuture;
use identity::Claims;
use net::Message;
use p256::ecdsa::SigningKey;
use schema::{Error, Name, native};
use wasmtime::component::{Accessor, HasData, Linker};
use wasmtime_wasi::HostWallClock;

use crate::bindings::component::types::Error as Failed;
use crate::bindings::identity::identity as served;
use crate::inner::{Identity, Inner};
use crate::state::State;
use crate::wire::Head;

/// What a principal signs with, and states of itself: its P-256 key, the locket's id as its
/// tokens' issuer, its principal as their subject, and the audiences it may ask tokens for.
pub(crate) struct Signer {
    key: Arc<SigningKey>,
    issuer: String,
    subject: String,
    /// The audiences its grant names; `None` for any.
    audiences: Option<Vec<String>>,
    wall: Arc<dyn HostWallClock + Send + Sync>,
}

impl Signer {
    /// Returns the signer of the component `name` of `inner`, which asks tokens for `audiences`
    /// alone where named.
    pub(crate) fn new(inner: &Inner, name: &Name, audiences: Option<Vec<String>>) -> Signer {
        Signer {
            audiences,
            ..Signer::of(&inner.identity, name, inner.wall.clone())
        }
    }

    /// Returns the signer of the component `name` of the kernel `identity` is, which asks tokens
    /// for any audience, issued by `wall`'s time.
    pub(crate) fn of(
        identity: &Identity,
        name: &Name,
        wall: Arc<dyn HostWallClock + Send + Sync>,
    ) -> Signer {
        Signer {
            key: Arc::new(identity.p256_key(name)),
            issuer: identity.locket().to_string(),
            subject: identity.principal(name).to_string(),
            audiences: None,
            wall,
        }
    }

    /// Returns its OIDC ID token for `audience`, issued now.
    pub(crate) fn token(&self, audience: &str) -> String {
        let issued = self.wall.now().as_secs();
        let claims = Claims::new(
            self.issuer.clone(),
            self.subject.clone(),
            audience.to_owned(),
            issued,
        );
        identity::token(&self.key, &claims)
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
    async fn key(accessor: &Accessor<T, Self>) -> Answer<String> {
        let key = accessor.with(|mut access| access.get().key.clone());
        Ok(Ok(identity::jwk(&key)))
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
            Ok(Ok(signer.token(&audience)))
        })
    }

    async fn sign(accessor: &Accessor<T, Self>, data: Vec<u8>) -> Answer<Vec<u8>> {
        let key = accessor.with(|mut access| access.get().key.clone());
        Ok(Ok(identity::sign(&key, &data).to_vec()))
    }
}

/// The kernel as `object` reaches it: a request to `object` of another host, and `object`'s own
/// tokens.
pub(crate) struct Objects {
    /// The kernel, once it is made.
    pub(crate) inner: Arc<OnceLock<Weak<Inner>>>,
    pub(crate) signer: Signer,
}

impl object::Kernel for Objects {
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

    fn token(&self, audience: &str) -> String {
        self.signer.token(audience)
    }
}
