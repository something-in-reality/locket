use std::borrow::Cow;
use std::path::Path;

use iroh_base::RelayUrl;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Host, Level, Locket, Root};
use crate::name::Name;
use crate::seed::Seed;

/// A host's identity: what it needs before it has a declaration. Whoever can write it controls the
/// host.
#[derive(Debug)]
pub struct Credential<L: Level> {
    seed: Seed<L>,
    contents: Contents,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Contents {
    names: Names,
    locket: Id<Locket>,
    relay: Option<RelayUrl>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Names {
    pub locket: Name,
    pub host: Name,
}

#[derive(Serialize, Deserialize)]
struct Persisted<'a> {
    level: Cow<'a, str>,
    seed: Zeroizing<[u8; 32]>,
    contents: Cow<'a, Contents>,
}

impl Format for Persisted<'_> {
    const NAME: &'static str = "a credential";
}

impl<L: Level> Credential<L> {
    /// The systemd credential of a NixOS host, and the name of the file that holds it.
    pub const NAME: &'static str = "locket";

    /// Reads the credential in the file at `path`.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = Zeroizing::new(fs_err::read(path.as_ref())?);
        Self::try_from(bytes.as_slice())
    }

    #[must_use]
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let persisted = Persisted {
            level: Cow::Borrowed(L::NAME),
            seed: Zeroizing::new(*self.seed.as_bytes()),
            contents: Cow::Borrowed(&self.contents),
        };
        Zeroizing::new(persisted.encode())
    }

    #[must_use]
    pub fn seed(&self) -> &Seed<L> {
        &self.seed
    }

    #[must_use]
    pub fn names(&self) -> &Names {
        &self.contents.names
    }

    #[must_use]
    pub fn locket(&self) -> Id<Locket> {
        self.contents.locket
    }

    /// Returns the relay that the locket had as the credential was made, by which other hosts find one that
    /// has no declaration yet, or `None` if it had none of its own.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.contents.relay.as_ref()
    }
}

impl Credential<Host> {
    pub const PATH: &'static str = "/boot/loader/credentials/locket.cred";

    pub const DARWIN_PATH: &'static str = "/Library/Application Support/locket/locket";

    /// Returns the credential of the host `names.host` under `root`.
    #[must_use]
    pub fn new(root: &Seed<Root>, names: Names, relay: Option<RelayUrl>) -> Self {
        let locket = root.child(&names.locket);
        let seed = locket.child(&names.host);
        Credential {
            seed,
            contents: Contents {
                locket: locket.id(),
                names,
                relay,
            },
        }
    }
}

impl<L: Level> TryFrom<&[u8]> for Credential<L> {
    type Error = Error;

    fn try_from(bytes: &[u8]) -> Result<Self> {
        let Persisted {
            level,
            seed,
            contents,
        } = Persisted::decode(bytes)?;
        if level != L::NAME {
            return Err(Error::Level {
                found: level.into_owned(),
                expected: L::NAME,
            });
        }
        Ok(Credential {
            seed: Seed::new(seed),
            contents: contents.into_owned(),
        })
    }
}
