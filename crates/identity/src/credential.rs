//! [`Credential`], a principal's identity on its host.

use std::borrow::Cow;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use iroh_base::RelayUrl;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Component, Host, Level, Locket, Root};
use crate::name::Name;
use crate::seed::Seed;

/// A principal's identity on its host: `Credential<Host>` for a host, or `Credential<Component>`
/// for a component.
///
/// A credential contains what a principal needs before it receives a declaration: its seed, the
/// names of its locket and host, the locket's id, which verifies a declaration's signature, and
/// the relay. Only the root seed can mint a host credential, and only a host credential can
/// derive a component credential ([`Credential::component`]).
///
/// A credential is trusted as read, like an SSH host key: anyone who can write a host's
/// credential controls that host.
///
/// # Examples
///
/// ```
/// use identity::{Credential, Host, Names, Root, Seed, Component};
///
/// let root = Seed::<Root>::generate();
/// let locket = root.child(&"dev".parse()?);
/// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
/// let credential = Credential::new(&root, names, None);
///
/// let read = Credential::<Host>::try_from(credential.to_bytes().as_slice())?;
/// assert_eq!(read.seed().id(), locket.child(&"dev-3".parse()?).id());
/// assert_eq!(read.locket(), locket.id());
///
/// let runner = credential.component(&"runner".parse()?);
/// let read = Credential::<Component>::try_from(runner.to_bytes().as_slice())?;
/// let expected = locket.child(&"dev-3".parse()?).component(&"runner".parse()?);
/// assert_eq!(read.seed().id(), expected.id());
/// assert_eq!(read.locket(), credential.locket());
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Debug)]
pub struct Credential<L: Level> {
    seed: Seed<L>,
    contents: Contents,
}

/// The contents of a credential other than the seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Contents {
    names: Names,
    locket: Id<Locket>,
    relay: Option<RelayUrl>,
}

/// The names in a credential: the name of its locket and the name of its host.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Names {
    /// The locket's name, under which the root seed derives the locket seed.
    pub locket: Name,
    /// The host's name, under which the locket seed derives the host seed.
    pub host: Name,
}

/// The persisted form of a credential: the level name, the seed bytes, then the contents.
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
    /// The name of the credential: the systemd credential `locket`
    /// (`$CREDENTIALS_DIRECTORY/locket`), stored on a NixOS host at [`Credential::PATH`].
    pub const NAME: &'static str = "locket";

    /// Reads the credential in the file at `path`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use identity::{Credential, Host};
    ///
    /// let credential = Credential::<Host>::read("/run/credentials/locket.service/locket")?;
    /// let endpoint_key = credential.seed().endpoint_key();
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the file cannot be read, and the errors of
    /// [`Credential::try_from`].
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = Zeroizing::new(fs_err::read(path.as_ref())?);
        Self::try_from(bytes.as_slice())
    }

    /// Returns the encoding of the credential, which is zeroized on drop.
    ///
    /// The encoding contains the seed. This is the only way to write a credential.
    #[must_use]
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let persisted = Persisted {
            level: Cow::Borrowed(L::NAME),
            seed: Zeroizing::new(*self.seed.as_bytes()),
            contents: Cow::Borrowed(&self.contents),
        };
        Zeroizing::new(persisted.encode())
    }

    /// Returns the encoding of the credential in standard base64, which is zeroized on drop: the
    /// form a sealed setting carries it in, since a setting is text. [`Credential::try_from`]
    /// reads it as it reads the encoding.
    #[must_use]
    pub fn to_base64(&self) -> Zeroizing<String> {
        Zeroizing::new(STANDARD.encode(self.to_bytes()))
    }

    /// Returns the principal's seed.
    #[must_use]
    pub fn seed(&self) -> &Seed<L> {
        &self.seed
    }

    /// Returns the names of the locket and of the host.
    #[must_use]
    pub fn names(&self) -> &Names {
        &self.contents.names
    }

    /// Returns the locket's id.
    #[must_use]
    pub fn locket(&self) -> Id<Locket> {
        self.contents.locket
    }

    /// Returns the relay that the locket declares, or `None` for a locket that uses only n0's
    /// relays.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.contents.relay.as_ref()
    }

    /// Returns the credential of the same principal and locket with `relay`, the relay that the
    /// locket now declares, or `None` to use only n0's relays.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
    /// let credential = Credential::new(&root, names.clone(), None);
    /// let relay = "https://relay.example.org".parse()?;
    /// let moved = credential.with_relay(Some(relay));
    /// let minted = Credential::new(&root, names, moved.relay().cloned());
    /// assert_eq!(moved.to_bytes(), minted.to_bytes());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn with_relay(self, relay: Option<RelayUrl>) -> Self {
        Credential {
            contents: Contents {
                relay,
                ..self.contents
            },
            ..self
        }
    }
}

impl Credential<Host> {
    /// The path of the credential on a NixOS host: `/loader/credentials/locket.cred` on its ESP,
    /// which is mounted at `/boot`. systemd reads credentials from the ESP, and the host's unit
    /// loads this one as the systemd credential `locket`. A provider writes it into the disk it
    /// creates; a person who sets up a machine themselves installs it.
    pub const PATH: &'static str = "/boot/loader/credentials/locket.cred";

    /// The path of the credential on a Mac: [`Credential::NAME`] in the daemon's state directory,
    /// `/Library/Application Support/locket`.
    pub const DARWIN_PATH: &'static str = "/Library/Application Support/locket/locket";

    /// Mints the credential of host `names.host` in locket `names.locket` under `root`.
    ///
    /// The locket seed is the child `names.locket` of `root`, and the host seed is the child
    /// `names.host` of the locket seed. `relay` is the relay that the locket declares.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let locket = root.child(&"dev".parse()?);
    /// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
    /// let relay = "https://relay.example.org".parse()?;
    /// let credential = Credential::new(&root, names, Some(relay));
    /// assert_eq!(credential.locket(), locket.id());
    /// let relay = credential.relay().map(|relay| relay.as_str());
    /// assert_eq!(relay, Some("https://relay.example.org/"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// Minting from a locket seed fails to compile:
    ///
    /// ```compile_fail,E0308
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
    /// let credential = Credential::new(&locket, names, None);
    /// # Ok::<(), identity::Error>(())
    /// ```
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

    /// Derives the credential of this host's component `name`: the component's seed
    /// ([`Seed::component`]), with this credential's names, locket id and relay.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
    /// let host = Credential::new(&root, names, None);
    /// let runner = host.component(&"runner".parse()?);
    /// assert_eq!(runner.seed().id(), host.seed().component(&"runner".parse()?).id());
    /// assert_eq!(runner.locket(), host.locket());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn component(&self, name: &Name) -> Credential<Component> {
        Credential {
            seed: self.seed.component(name),
            contents: self.contents.clone(),
        }
    }
}

impl<L: Level> TryFrom<&[u8]> for Credential<L> {
    type Error = Error;

    /// Decodes a credential from its encoding, or from the encoding in standard base64
    /// ([`Credential::to_base64`]), with ASCII whitespace around it. The encoding starts with its
    /// version, a byte below every character of base64.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Version`] if another version of locket wrote the bytes, [`Error::Base64`]
    /// if they are text that is not base64, [`Error::Decode`] if they are not the encoding of a
    /// credential, and [`Error::Level`] if they are the credential of another level.
    fn try_from(bytes: &[u8]) -> Result<Self> {
        let text = bytes.trim_ascii();
        let decoded;
        let bytes = if text.first().is_some_and(u8::is_ascii_graphic) {
            let format = Persisted::NAME;
            decoded = Zeroizing::new(
                STANDARD
                    .decode(text)
                    .map_err(|_| Error::Base64 { format })?,
            );
            decoded.as_slice()
        } else {
            bytes
        };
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

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use proptest::prelude::*;

    use super::*;
    use crate::fixture;

    /// The host `dev-3` of the locket `dev`.
    const NAMES: Names = Names {
        locket: Name::from_static("dev"),
        host: Name::from_static("dev-3"),
    };

    /// A component of `dev-3`.
    const RUNNER: Name = Name::from_static("runner");

    /// The relay in the known answers that have one.
    const RELAY: &str = "https://relay.example.org";

    // Credentials framed by hand from seeds and ids computed by independent BLAKE3 and Ed25519
    // implementations, as version, level, seed, names, locket id and relay. They are the host
    // `dev-3` of `dev` and then its component `runner`, each with and without the relay.
    const KNOWN: [&str; 4] = [
        "0004486f73748f822e972d5a922dba6b380b09421a67a7e2be286bdb2a5c6b77de446568cd54\
         03646576056465762d33\
         aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d\
         011a68747470733a2f2f72656c61792e6578616d706c652e6f72672f",
        "0004486f73748f822e972d5a922dba6b380b09421a67a7e2be286bdb2a5c6b77de446568cd54\
         03646576056465762d33\
         aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d\
         00",
        "0009436f6d706f6e656e7430210c3ce9c53ae5d8c73b2e5b8911c48251734cc690aa9fb55a5e204ddb5cd2\
         03646576056465762d33\
         aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d\
         011a68747470733a2f2f72656c61792e6578616d706c652e6f72672f",
        "0009436f6d706f6e656e7430210c3ce9c53ae5d8c73b2e5b8911c48251734cc690aa9fb55a5e204ddb5cd2\
         03646576056465762d33\
         aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d\
         00",
    ];

    /// Returns the credential of `dev-3` under the known-answer root, on `relay`.
    fn known(relay: Option<&str>) -> Credential<Host> {
        let relay = relay.map(|relay| relay.parse().expect("a relay's URL"));
        Credential::new(&fixture::known_root(), NAMES, relay)
    }

    #[test]
    fn a_hosts_credential_encodes_as_its_known_answer() {
        for (relay, known_bytes) in [Some(RELAY), None].into_iter().zip(&KNOWN[..2]) {
            let host = known(relay);
            assert_eq!(hex::encode(&*host.to_bytes()), *known_bytes);
            let bytes = Zeroizing::new(hex::decode(known_bytes).expect("the vector is hex"));
            let read = Credential::<Host>::try_from(bytes.as_slice()).expect("a host's credential");
            assert_eq!(read.seed().id(), host.seed().id());
            assert_eq!(read.names(), &NAMES);
            assert_eq!(read.locket(), host.locket());
            assert_eq!(read.relay(), host.relay());
        }
    }

    #[test]
    fn a_components_credential_encodes_as_its_known_answer() {
        for (relay, known_bytes) in [Some(RELAY), None].into_iter().zip(&KNOWN[2..]) {
            let runner = known(relay).component(&RUNNER);
            assert_eq!(hex::encode(&*runner.to_bytes()), *known_bytes);
            let bytes = Zeroizing::new(hex::decode(known_bytes).expect("the vector is hex"));
            let read = Credential::<Component>::try_from(bytes.as_slice())
                .expect("a component's credential");
            assert_eq!(read.seed().id(), runner.seed().id());
            assert_eq!(read.locket(), runner.locket());
            assert_eq!(read.relay(), runner.relay());
        }
    }

    #[test]
    fn a_credential_reads_from_its_base64_as_from_its_encoding() {
        let host = known(Some(RELAY));
        let text = format!("{}\n", *host.to_base64());
        let read = Credential::<Host>::try_from(text.as_bytes()).expect("a host's credential");
        assert_eq!(*read.to_bytes(), *host.to_bytes());
        let refused = Credential::<Host>::try_from(b"not base64!".as_slice());
        assert_matches!(
            refused,
            Err(Error::Base64 {
                format: "a credential"
            })
        );
    }

    #[test]
    fn a_credential_round_trips_and_refuses_another_level() {
        let host = Credential::new(&fixture::known_root(), NAMES, None);
        let bytes = host.to_bytes();
        let read = Credential::<Host>::try_from(bytes.as_slice()).expect("a host's credential");
        assert_eq!(*read.to_bytes(), *bytes);
        let runner = host.component(&RUNNER).to_bytes();
        let read = Credential::<Host>::try_from(runner.as_slice());
        assert_matches!(read, Err(Error::Level { found, expected: "Host" }) if found == "Component");
    }

    #[test]
    fn a_components_credential_derives_from_its_hosts() {
        let root = fixture::known_root();
        let credential = Credential::new(&root, NAMES, None).component(&RUNNER);
        let host = root.child(&NAMES.locket).child(&NAMES.host);
        assert_eq!(credential.seed().id(), host.component(&RUNNER).id());
    }

    proptest! {
        #[test]
        fn credential_round_trips(
            root in any::<[u8; 32]>(),
            locket_name in any::<Name>(),
            host in any::<Name>(),
            relay in proptest::option::of("https://[a-z]{1,12}\\.example\\.org(:[1-9][0-9]{0,3})?"),
        ) {
            let root = fixture::seed::<Root>(root);
            let names = Names { locket: locket_name, host };
            let relay = relay.map(|relay| relay.parse().expect("a relay's URL"));
            let minted = Credential::new(&root, names, relay);
            let bytes = minted.to_bytes();
            let read = Credential::<Host>::try_from(bytes.as_slice()).expect("the credential decodes");
            prop_assert_eq!(read.seed().id(), minted.seed().id());
            prop_assert_eq!(&read.contents.names, &minted.contents.names);
            prop_assert_eq!(read.locket(), minted.locket());
            prop_assert_eq!(read.relay(), minted.relay());
            prop_assert_eq!(&*read.to_bytes(), &*bytes);
        }
    }
}
