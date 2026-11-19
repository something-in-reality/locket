//! [`Id`]: the public half of a [`Seed`](crate::Seed), its endpoint id typed by level. A
//! credential carries ids, and the network dials and authenticates the endpoint id inside.

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use iroh_base::{EndpointId, Signature};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::level::{Cluster, Host, Level};

/// The context of every admission signature: the bytes a signed message begins with, so the
/// cluster key's signature over an endpoint id signs nothing else.
const ADMISSION: &[u8] = b"belmont 2026-11-18 endpoint admission";

/// Returns the message the cluster key signs to admit `endpoint`: [`ADMISSION`], then the id's
/// 32 bytes.
pub(crate) fn admission(endpoint: &EndpointId) -> Vec<u8> {
    [ADMISSION, endpoint.as_bytes()].concat()
}

/// The public half of a [`Seed<L>`](crate::Seed): its endpoint id, typed by level.
///
/// [`Seed::id`](crate::Seed::id) derives it. `Display` and `FromStr` use iroh's text form, and
/// serde writes the bare endpoint id, so an `Id<L>` and an [`EndpointId`] encode alike. A host's
/// id converts into the [`EndpointId`] its endpoint binds, and an endpoint's id into the id of
/// the host that binds it; the cluster's and the root's bind no endpoint and convert into none.
///
/// # Examples
///
/// ```
/// use identity::{Cluster, EndpointId, Host, Id, Root, Seed};
///
/// let cluster = Seed::<Root>::generate().child(&"dev".parse()?);
/// let id: Id<Cluster> = cluster.id();
/// assert_eq!(id.to_string().parse::<Id<Cluster>>()?, id);
/// let host = cluster.child(&"dev-3".parse()?);
/// let id: Id<Host> = host.id();
/// assert_eq!(EndpointId::from(id), host.endpoint_key().public());
/// assert_eq!(Id::<Host>::from(host.endpoint_key().public()), id);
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
}

impl Id<Cluster> {
    /// Verifies `signature`, the cluster seed's [`Seed::sign`](crate::Seed::sign) over
    /// `endpoint`, against this id.
    ///
    /// # Errors
    ///
    /// [`Error::Signature`] when another key made the signature, or it signs another endpoint's
    /// id.
    pub fn verify(&self, endpoint: &EndpointId, signature: &Signature) -> Result<()> {
        self.endpoint_id
            .verify(&admission(endpoint), signature)
            .map_err(|_| Error::Signature)
    }
}

/// Returns the endpoint id: the ed25519 public key the network dials and authenticates. A host is
/// the one level with an endpoint, so a cluster's or a root's id converts to none.
impl From<Id<Host>> for EndpointId {
    fn from(id: Id<Host>) -> Self {
        id.endpoint_id
    }
}

/// Returns the id of the host whose endpoint `endpoint_id` is: a record's author and a
/// connection's remote are endpoint ids, and a fold and a topology key a host by its id.
impl From<EndpointId> for Id<Host> {
    fn from(endpoint_id: EndpointId) -> Self {
        Id::new(endpoint_id)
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
    /// [`Error::Id`] when the text fails to parse as an ed25519 public key.
    fn from_str(text: &str) -> Result<Self> {
        text.parse().map(Id::new).map_err(|source| Error::Id {
            found: text.to_owned(),
            source,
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
    use crate::level::Cluster;

    #[test]
    fn text_other_than_an_endpoint_id_is_refused() {
        let short = "ab".repeat(31);
        let off_curve = format!("02{}", "00".repeat(31));
        for text in ["", "dev-3", short.as_str(), off_curve.as_str()] {
            let refusal = text.parse::<Id<Cluster>>().expect_err(text);
            assert!(matches!(refusal, Error::Id { .. }), "{refusal}");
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
