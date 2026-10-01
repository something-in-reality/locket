//! [`Id`]: the public half of a [`Seed`](crate::Seed), its endpoint id typed by level. A lock
//! records ids, a credential carries them, the network dials the endpoint id inside, and an SSH
//! signature verifies against one.

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use iroh_base::EndpointId;
use serde::{Deserialize, Serialize};
use ssh_key::public::Ed25519PublicKey;
use ssh_key::{PublicKey, SshSig};

use crate::error::{Error, Result};
use crate::level::{self, Level};

/// The public half of a [`Seed<L>`](crate::Seed): its endpoint id, typed by level.
///
/// [`Seed::id`](crate::Seed::id) derives it. `Display` and `FromStr` use iroh's text form, and
/// serde writes the bare endpoint id, so an `Id<L>` and an [`EndpointId`] encode alike.
///
/// # Examples
///
/// ```
/// use identity::{Cluster, EndpointId, Id, Root, Seed};
///
/// let cluster = Seed::<Root>::generate().child(&"dev".parse()?);
/// let id: Id<Cluster> = cluster.id();
/// assert_eq!(id.to_string().parse::<Id<Cluster>>()?, id);
/// assert_eq!(EndpointId::from(id), id.endpoint_id());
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

    /// Returns the endpoint id: the ed25519 public key the network dials and authenticates.
    #[must_use]
    pub fn endpoint_id(self) -> EndpointId {
        self.endpoint_id
    }

    /// Verifies `signature` as this id's SSH signature over `message` under `namespace`, as
    /// [`Seed::sign`](crate::Seed::sign) makes one.
    ///
    /// # Errors
    ///
    /// [`Error::Signature`] when the signature names another key or another namespace, or fails
    /// to verify over `message`.
    pub fn verify(self, namespace: &str, message: &[u8], signature: &SshSig) -> Result<()> {
        PublicKey::from(self)
            .verify(namespace, message, signature)
            .map_err(|source| Error::Signature {
                namespace: namespace.to_owned(),
                source,
            })
    }
}

/// Returns the id in SSH's form: an `ssh-ed25519` public key, which `to_openssh` writes as a
/// repository registers it.
impl<L: Level> From<Id<L>> for PublicKey {
    fn from(id: Id<L>) -> Self {
        PublicKey::from(Ed25519PublicKey(*id.endpoint_id.as_bytes()))
    }
}

impl<L: Level> From<Id<L>> for EndpointId {
    fn from(id: Id<L>) -> Self {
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
        write!(f, "Id<{}>({})", level::name::<L>(), self.endpoint_id)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::encoding;
    use crate::fixture;
    use crate::level::{Cluster, Host};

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
        assert_eq!(format!("{id:?}"), format!("Id<Host>({})", id.endpoint_id()));
    }

    proptest! {
        // An id reads back from its text, and encodes as its bare endpoint id.
        #[test]
        fn id_round_trips_as_its_endpoint_id(id in fixture::id::<Host>()) {
            prop_assert_eq!(id.to_string().parse::<Id<Host>>().expect("an id"), id);
            prop_assert_eq!(id.to_string(), id.endpoint_id().to_string());
            prop_assert_eq!(EndpointId::from(id), id.endpoint_id());
            let bytes = encoding::encode(&id);
            prop_assert_eq!(&bytes, &encoding::encode(&id.endpoint_id()));
            prop_assert_eq!(postcard::from_bytes::<Id<Host>>(&bytes).expect("an id"), id);
        }
    }
}
