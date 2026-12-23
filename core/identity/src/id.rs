use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use iroh_base::{EndpointId, Signature};
use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::level::{Host, Level, Locket};

/// The public half of a [`Seed<L>`](crate::Seed): the id of its endpoint.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id<L> {
    endpoint_id: EndpointId,
    #[serde(skip)]
    level: PhantomData<L>,
}

impl<L: Level> Id<L> {
    pub(crate) fn new(endpoint_id: EndpointId) -> Self {
        Id {
            endpoint_id,
            level: PhantomData,
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        self.endpoint_id.as_bytes()
    }

    /// Returns the id in z-base-32, as iroh and pkarr write a key in a domain name.
    #[must_use]
    pub fn to_z32(&self) -> String {
        self.endpoint_id.to_z32()
    }

    pub fn from_z32(text: &str) -> Result<Self> {
        EndpointId::from_z32(text)
            .map(Id::new)
            .map_err(|source| Error::Value {
                expected: "an endpoint id, 52 z-base-32 characters",
                found: text.to_owned(),
                source: Some(source),
            })
    }

    /// Checks that the id's seed signed `message`.
    pub fn verify(&self, message: &[u8], signature: &Signature) -> Result<()> {
        self.endpoint_id
            .verify(message, signature)
            .map_err(|_| Error::Signature)
    }
}

impl From<Id<Host>> for EndpointId {
    fn from(id: Id<Host>) -> Self {
        id.endpoint_id
    }
}

impl From<Id<Locket>> for EndpointId {
    fn from(id: Id<Locket>) -> Self {
        id.endpoint_id
    }
}

impl<L: Level> fmt::Display for Id<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.endpoint_id, f)
    }
}

impl<L: Level> FromStr for Id<L> {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        text.parse().map(Id::new).map_err(|source| Error::Value {
            expected: "an endpoint id, 64 hex or 52 base32 characters",
            found: text.to_owned(),
            source: Some(source),
        })
    }
}

impl<L> Schema for Id<L> {
    const SCHEMA: &'static NamedType = <[u8; 32]>::SCHEMA;
}

impl<L: Level> fmt::Debug for Id<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id<{}>({})", L::NAME, self.endpoint_id)
    }
}
