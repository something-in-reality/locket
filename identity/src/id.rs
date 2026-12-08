//! [`Id`], a seed's endpoint id typed by level, and the message a declaration's signature signs.

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use iroh_base::{EndpointId, Signature};
use locket::declaration::{Declaration, HostId, Signed};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::level::{Component, Host, Level, Locket};

/// The prefix of every message the locket key signs, so its signature over a declaration signs
/// nothing else.
const DECLARATION: &[u8] = b"locket 2026-12-08 declaration";

/// Returns the message the locket key signs for `declaration`: [`DECLARATION`], then its bytes.
pub(crate) fn declaration(declaration: &[u8]) -> Vec<u8> {
    [DECLARATION, declaration].concat()
}

/// The public half of a [`Seed<L>`](crate::Seed): its endpoint id, typed by level.
///
/// Created by [`Seed::id`](crate::Seed::id). `Display`, `FromStr` and serde use the endpoint id's
/// forms, so an `Id<L>` and an [`EndpointId`] encode alike. Only a host's and a component's ids
/// convert into an [`EndpointId`]: the locket and the root bind no endpoint.
///
/// # Examples
///
/// ```
/// use identity::{Locket, EndpointId, Host, Id, Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
/// let id: Id<Locket> = locket.id();
/// assert_eq!(id.to_string().parse::<Id<Locket>>()?, id);
/// let host = locket.child(&"dev-3".parse()?);
/// let id: Id<Host> = host.id();
/// assert_eq!(EndpointId::from(id), host.endpoint_key().public());
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id<L> {
    endpoint_id: EndpointId,
    #[serde(skip)]
    level: PhantomData<L>,
}

impl<L: Level> Id<L> {
    /// Returns the id of `endpoint_id`.
    pub(crate) fn new(endpoint_id: EndpointId) -> Self {
        Id {
            endpoint_id,
            level: PhantomData,
        }
    }

    /// Returns the ed25519 public key's 32 bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        self.endpoint_id.as_bytes()
    }
}

impl Id<Locket> {
    /// Returns the declaration `signed` holds, where this locket's key signed it
    /// ([`Seed::sign`](crate::Seed::sign)).
    ///
    /// # Errors
    ///
    /// [`Error::Signature`] where the signature is not this locket key's over the bytes, and
    /// [`Error::Decode`] where the bytes are no declaration.
    pub fn open(&self, signed: &Signed) -> Result<Declaration> {
        let signature = <[u8; 64]>::try_from(signed.signature.as_slice());
        let signature = Signature::from_bytes(&signature.map_err(|_| Error::Signature)?);
        self.endpoint_id
            .verify(&declaration(&signed.declaration), &signature)
            .map_err(|_| Error::Signature)?;
        postcard::from_bytes(&signed.declaration).map_err(|source| Error::Decode {
            format: "a declaration",
            source,
        })
    }
}

/// Returns the endpoint id the host binds.
impl From<Id<Host>> for EndpointId {
    fn from(id: Id<Host>) -> Self {
        id.endpoint_id
    }
}

/// Returns the id the declaration states the host with.
impl From<Id<Host>> for HostId {
    fn from(id: Id<Host>) -> Self {
        HostId::from(id.endpoint_id)
    }
}

/// Returns the endpoint id the component binds.
impl From<Id<Component>> for EndpointId {
    fn from(id: Id<Component>) -> Self {
        id.endpoint_id
    }
}

impl<L: Level> fmt::Display for Id<L> {
    /// Writes the endpoint id in iroh's text form: 64 lowercase hex characters.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.endpoint_id, f)
    }
}

impl<L: Level> FromStr for Id<L> {
    type Err = Error;

    /// Parses an endpoint id in iroh's text form: hex or base32.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not an endpoint id.
    fn from_str(text: &str) -> Result<Self> {
        text.parse().map(Id::new).map_err(|source| Error::Value {
            expected: "an endpoint id, 64 hex or 52 base32 characters",
            found: text.to_owned(),
            source: Some(source),
        })
    }
}

impl<L: Level> fmt::Debug for Id<L> {
    /// Writes the level and the endpoint id's hex, as `Id<Host>(…)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id<{}>({})", L::NAME, self.endpoint_id)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::fixture;

    #[test]
    fn text_other_than_an_endpoint_id_is_refused() {
        let short = "ab".repeat(31);
        let off_curve = format!("02{}", "00".repeat(31));
        for text in ["", "dev-3", short.as_str(), off_curve.as_str()] {
            let refusal = text.parse::<Id<Locket>>().expect_err(text);
            assert!(matches!(refusal, Error::Value { .. }), "{refusal}");
        }
    }

    #[test]
    fn debug_names_the_level_and_the_endpoint_id() {
        let id = fixture::seed::<Host>([7; 32]).id();
        assert_eq!(format!("{id:?}"), format!("Id<Host>({id})"));
    }

    proptest! {
        // An id reads back from its text, and encodes as its bare endpoint id.
        #[test]
        fn id_round_trips_as_its_endpoint_id(id in fixture::id::<Host>()) {
            let endpoint_id = EndpointId::from(id);
            prop_assert_eq!(id.to_string().parse::<Id<Host>>().expect("an id"), id);
            prop_assert_eq!(id.to_string(), endpoint_id.to_string());
            let bytes = postcard::to_allocvec(&id).expect("an id encodes");
            prop_assert_eq!(&bytes, &postcard::to_allocvec(&endpoint_id).expect("an endpoint id"));
            prop_assert_eq!(postcard::from_bytes::<Id<Host>>(&bytes).expect("an id"), id);
        }
    }
}
