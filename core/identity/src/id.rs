//! [`Id`], a seed's endpoint id typed by level, and the admission signature's message.

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use iroh_base::{EndpointId, Signature};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::level::{Host, Level, Locket, Log, Unit};

/// The prefix of every admission message, so the locket key's signature over an endpoint id
/// signs nothing else.
// Every admission is signed over these bytes.
const ADMISSION: &[u8] = b"locket 2026-12-04 endpoint admission";

/// Returns the message the locket key signs to admit `endpoint`: [`ADMISSION`], then its 32
/// bytes.
pub(crate) fn admission(endpoint: &EndpointId) -> Vec<u8> {
    [ADMISSION, endpoint.as_bytes()].concat()
}

/// The public half of a [`Seed<L>`](crate::Seed): its endpoint id, typed by level.
///
/// Created by [`Seed::id`](crate::Seed::id). `Display`, `FromStr` and serde use the endpoint id's
/// forms, so an `Id<L>` and an [`EndpointId`] encode alike. Only a host's, a unit's and the
/// log's ids convert into an [`EndpointId`]: the locket and the root bind no endpoint.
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

    /// Returns the id in z-base-32, the form iroh and pkarr name a key in a domain name: 52
    /// lower-case letters and digits, short enough for a cloud label's value where the hex form
    /// is not.
    #[must_use]
    pub fn to_z32(&self) -> String {
        self.endpoint_id.to_z32()
    }
}

impl Id<Locket> {
    /// Verifies that `signature` is this locket's [`Seed::sign`](crate::Seed::sign) over
    /// `endpoint`.
    ///
    /// # Errors
    ///
    /// [`Error::Signature`] if it is not.
    pub fn verify(&self, endpoint: &EndpointId, signature: &Signature) -> Result<()> {
        self.endpoint_id
            .verify(&admission(endpoint), signature)
            .map_err(|_| Error::Signature)
    }
}

/// Returns the endpoint id the host binds.
impl From<Id<Host>> for EndpointId {
    fn from(id: Id<Host>) -> Self {
        id.endpoint_id
    }
}

/// Returns the endpoint id the unit binds.
impl From<Id<Unit>> for EndpointId {
    fn from(id: Id<Unit>) -> Self {
        id.endpoint_id
    }
}

/// Returns the endpoint id the log is served on, by whichever host holds it.
impl From<Id<Log>> for EndpointId {
    fn from(id: Id<Log>) -> Self {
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
    use crate::level::Locket;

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
