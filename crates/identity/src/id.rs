//! [`Id`], a seed's endpoint id typed by level.

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use iroh_base::{EndpointId, Signature};
use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::level::{Component, Host, Level, Locket};

/// The public half of a [`Seed<L>`](crate::Seed): its endpoint id, typed by level.
///
/// Created by [`Seed::id`](crate::Seed::id). `Display`, `FromStr` and serde use the formats of
/// the endpoint id, so an `Id<L>` and an [`EndpointId`] have the same encoding: the postcard
/// encoding is the 32 bytes of the key, and decoding rejects bytes that are not an ed25519 public
/// key. The id of a host, a component or a locket converts into an [`EndpointId`]; the locket's
/// id is the operator's endpoint. The root does not bind an endpoint. A locket's id verifies
/// signatures made by the locket's seed ([`Id::verify`]).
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

    /// Returns the 32 bytes of the ed25519 public key.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        self.endpoint_id.as_bytes()
    }

    /// Returns the id in z-base-32, the form iroh and pkarr use for a key in a domain name: 52
    /// lowercase letters and digits. Unlike the hex form, it is short enough for the value of a
    /// cloud label.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Id, Locket, Root, Seed};
    ///
    /// let id = Seed::<Root>::generate().child(&"dev".parse()?).id();
    /// let z32 = id.to_z32();
    /// assert_eq!(z32.len(), 52);
    /// assert_eq!(Id::<Locket>::from_z32(&z32)?, id);
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn to_z32(&self) -> String {
        self.endpoint_id.to_z32()
    }

    /// Parses an id from the z-base-32 form returned by [`Id::to_z32`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Value`] if the text is not an endpoint id in z-base-32.
    pub fn from_z32(text: &str) -> Result<Self> {
        EndpointId::from_z32(text)
            .map(Id::new)
            .map_err(|source| Error::Value {
                expected: "an endpoint id, 52 z-base-32 characters",
                found: text.to_owned(),
                source: Some(source),
            })
    }
}

impl Id<Locket> {
    /// Verifies that the locket's seed signed `message` with `signature`
    /// ([`Seed::sign`](crate::Seed::sign)).
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let signature = locket.sign(b"serial 1");
    /// assert!(locket.id().verify(b"serial 1", &signature).is_ok());
    /// assert!(locket.id().verify(b"serial 2", &signature).is_err());
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Signature`] if `signature` is not a signature of `message` by the locket's
    /// seed.
    pub fn verify(&self, message: &[u8], signature: &Signature) -> Result<()> {
        self.endpoint_id
            .verify(message, signature)
            .map_err(|_| Error::Signature)
    }
}

/// Returns the endpoint id that the host binds.
impl From<Id<Host>> for EndpointId {
    fn from(id: Id<Host>) -> Self {
        id.endpoint_id
    }
}

/// Returns the endpoint id that the operator binds with the locket's key.
impl From<Id<Locket>> for EndpointId {
    fn from(id: Id<Locket>) -> Self {
        id.endpoint_id
    }
}

/// Returns the endpoint id that the component binds.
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
    /// Returns [`Error::Value`] if the text is not an endpoint id.
    fn from_str(text: &str) -> Result<Self> {
        text.parse().map(Id::new).map_err(|source| Error::Value {
            expected: "an endpoint id, 64 hex or 52 base32 characters",
            found: text.to_owned(),
            source: Some(source),
        })
    }
}

impl<L> Schema for Id<L> {
    /// The schema of 32 bytes, the endpoint key.
    const SCHEMA: &'static NamedType = <[u8; 32]>::SCHEMA;
}

impl<L: Level> fmt::Debug for Id<L> {
    /// Writes the level and the endpoint id in hex, as `Id<Host>(…)`.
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
    fn debug_names_the_level_and_the_endpoint_id() {
        let id = fixture::seed::<Host>([7; 32]).id();
        assert_eq!(format!("{id:?}"), format!("Id<Host>({id})"));
    }

    // The z-base-32 form of an id is the bytes of its key in the z-base-32 alphabet. The expected
    // value is the first public key from RFC 8032, encoded by hand.
    #[test]
    fn z_base_32_writes_the_known_answer() {
        let id: Id<Locket> = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .expect("RFC 8032's public key");
        let z32 = "47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy";
        assert_eq!(id.to_z32(), z32);
        assert_eq!(Id::<Locket>::from_z32(z32).expect("an id"), id);
    }

    proptest! {
        // An id round-trips through its z-base-32 form, which is 52 z-base-32 letters and digits.
        #[test]
        fn id_round_trips_as_z32(id in fixture::id::<Host>()) {
            let z32 = id.to_z32();
            prop_assert_eq!(z32.len(), 52);
            prop_assert!(z32.bytes().all(|byte| b"ybndrfg8ejkmcpqxot1uwisza345h769".contains(&byte)));
            prop_assert_eq!(Id::<Host>::from_z32(&z32).expect("an id"), id);
        }

        // An id round-trips through its text, and has the same encoding as its endpoint id.
        #[test]
        fn id_round_trips_as_its_endpoint_id(id in fixture::id::<Host>()) {
            let endpoint_id = EndpointId::from(id);
            prop_assert_eq!(id.to_string().parse::<Id<Host>>().expect("an id"), id);
            prop_assert_eq!(id.to_string(), endpoint_id.to_string());
            let bytes = postcard::to_allocvec(&id).expect("an id encodes");
            prop_assert_eq!(&bytes, &postcard::to_allocvec(&endpoint_id).expect("an endpoint id"));
            prop_assert_eq!(postcard::from_bytes::<Id<Host>>(&bytes).expect("an id"), id);
        }

        // A locket's signature verifies under its id for the message it signed, and is refused
        // for any other message or any other locket's id.
        #[test]
        fn a_signature_verifies_only_its_message_and_signer(
            seed in any::<[u8; 32]>(),
            other in any::<[u8; 32]>(),
            message in any::<Vec<u8>>(),
            another in any::<Vec<u8>>(),
        ) {
            prop_assume!(seed != other && message != another);
            let locket = fixture::seed::<Locket>(seed);
            let signature = locket.sign(&message);
            prop_assert!(locket.id().verify(&message, &signature).is_ok());
            let refused = locket.id().verify(&another, &signature);
            prop_assert!(matches!(refused, Err(Error::Signature)), "{refused:?}");
            let refused = fixture::seed::<Locket>(other).id().verify(&message, &signature);
            prop_assert!(matches!(refused, Err(Error::Signature)), "{refused:?}");
        }
    }
}
