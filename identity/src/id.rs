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
/// Created by [`Seed::id`](crate::Seed::id). `Display`, `FromStr` and serde use the endpoint id's
/// forms, so an `Id<L>` and an [`EndpointId`] encode alike: its postcard is the key's 32 bytes,
/// and decoding refuses bytes that are no ed25519 public key. A host's, a component's and a
/// locket's ids convert into an [`EndpointId`]: the locket's is the operator's endpoint. The root
/// binds no endpoint. A locket's id verifies what its seed signs ([`Id::verify`]).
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
    /// lowercase letters and digits, short enough for a cloud label's value where the hex form
    /// is not.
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

    /// Parses an id from its z-base-32 form, as [`Id::to_z32`] writes it.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not an endpoint id in z-base-32.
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
    /// [`Error::Signature`] where the signature is not the locket's seed's over `message`.
    pub fn verify(&self, message: &[u8], signature: &Signature) -> Result<()> {
        self.endpoint_id
            .verify(message, signature)
            .map_err(|_| Error::Signature)
    }
}

/// Returns the endpoint id the host binds.
impl From<Id<Host>> for EndpointId {
    fn from(id: Id<Host>) -> Self {
        id.endpoint_id
    }
}

/// Returns the endpoint id the operator binds, under the locket's key.
impl From<Id<Locket>> for EndpointId {
    fn from(id: Id<Locket>) -> Self {
        id.endpoint_id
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

impl<L> Schema for Id<L> {
    /// 32 bytes': the endpoint key's.
    const SCHEMA: &'static NamedType = <[u8; 32]>::SCHEMA;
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

    // Bytes that are no ed25519 public key do not decode as an id.
    #[test]
    fn bytes_off_the_curve_are_no_id() {
        let off_curve = (0..=u8::MAX)
            .map(|byte| {
                let mut bytes = [0; 32];
                bytes[0] = byte;
                bytes
            })
            .find(|bytes| EndpointId::from_bytes(bytes).is_err())
            .expect("bytes that are no ed25519 public key");
        let encoded = postcard::to_allocvec(&off_curve).expect("bytes encode");
        assert!(postcard::from_bytes::<Id<Host>>(&encoded).is_err());
    }

    // A locket's signature verifies under its own id alone, and over its own message alone.
    #[test]
    fn a_signature_verifies_under_its_locket_and_message_alone() {
        let (locket, other) = (
            fixture::seed::<Locket>([1; 32]),
            fixture::seed::<Locket>([2; 32]),
        );
        let signature = locket.sign(b"one");
        assert!(locket.id().verify(b"one", &signature).is_ok());
        assert!(matches!(
            locket.id().verify(b"two", &signature),
            Err(Error::Signature)
        ));
        assert!(matches!(
            other.id().verify(b"one", &signature),
            Err(Error::Signature)
        ));
    }

    // An id's z-base-32 form is the key's bytes in z-base-32's alphabet: RFC 8032's first public
    // key, encoded by hand.
    #[test]
    fn z32_writes_the_key_in_z_base_32() {
        let id: Id<Locket> = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .expect("RFC 8032's public key");
        let z32 = "47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy";
        assert_eq!(id.to_z32(), z32);
        assert_eq!(Id::<Locket>::from_z32(z32).expect("an id"), id);
    }

    #[test]
    fn text_other_than_an_id_in_z_base_32_is_refused() {
        let id = fixture::seed::<Locket>([3; 32]).id();
        let short = &id.to_z32()[..51];
        let upper = id.to_z32().to_ascii_uppercase();
        let hex = id.to_string();
        for text in ["", "dev-3", short, upper.as_str(), hex.as_str()] {
            let refusal = Id::<Locket>::from_z32(text).expect_err(text);
            assert!(matches!(refusal, Error::Value { .. }), "{refusal}");
        }
    }

    proptest! {
        // An id reads back from its z-base-32 form, of 52 of z-base-32's letters and digits.
        #[test]
        fn id_round_trips_as_z32(id in fixture::id::<Host>()) {
            let z32 = id.to_z32();
            prop_assert_eq!(z32.len(), 52);
            prop_assert!(z32.bytes().all(|byte| b"ybndrfg8ejkmcpqxot1uwisza345h769".contains(&byte)));
            prop_assert_eq!(Id::<Host>::from_z32(&z32).expect("an id"), id);
        }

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
