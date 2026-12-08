//! [`Credential`], a principal's identity on its host.

use std::borrow::Cow;
#[cfg(unix)]
use std::path::Path;

use iroh_base::RelayUrl;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Component, Host, Level, Locket, Root};
use crate::name::Name;
use crate::seed::Seed;

/// A principal's identity on its host: a host's, `Credential<Host>`, or a component's,
/// `Credential<Component>`.
///
/// A credential holds what a principal needs before it can read the log: its seed, the names of
/// its locket and host, the locket's id, the ids of the store hosts, which serve the log, when it
/// was placed, and the relay. Only the root seed mints a host's, and only a host's derives a
/// component's ([`Credential::component`]). A principal whose credential's store hosts have all
/// left the log's store hosts finds no log until it is placed again.
///
/// A credential is trusted as read, as an SSH host key is: whoever can write a host's ESP holds
/// that host.
///
/// # Examples
///
/// ```
/// use identity::{Credential, Host, Names, Root, Seed, Component};
///
/// let root = Seed::<Root>::generate();
/// let locket = root.child(&"dev".parse()?);
/// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
/// let credential = Credential::new(&root, names, &["dev-3".parse()?], None);
///
/// let read = Credential::<Host>::try_from(credential.to_bytes().as_slice())?;
/// assert_eq!(read.seed().id(), locket.child(&"dev-3".parse()?).id());
/// assert_eq!(read.locket(), locket.id());
/// assert_eq!(read.stores(), [locket.child(&"dev-3".parse()?).id()]);
///
/// let runner = credential.component(&"runner".parse()?);
/// let read = Credential::<Component>::try_from(runner.to_bytes().as_slice())?;
/// let expected = locket.child(&"dev-3".parse()?).component(&"runner".parse()?);
/// assert_eq!(read.seed().id(), expected.id());
/// assert_eq!(read.stores(), credential.stores());
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Debug)]
pub struct Credential<L: Level> {
    seed: Seed<L>,
    contents: Contents,
}

/// What a credential carries beside the seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Contents {
    names: Names,
    locket: Id<Locket>,
    stores: Vec<Id<Host>>,
    relay: Option<RelayUrl>,
}

/// The names a credential carries: its locket's and its host's.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Names {
    /// The locket's name, under which the root seed derives the locket seed.
    pub locket: Name,
    /// The host's name, under which the locket seed derives the host seed.
    pub host: Name,
}

/// A credential's persisted form: the level's name, the seed's bytes, then the contents.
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
    /// The credential's name as a file at the root of the ESP ([`Credential::PATH`]) and as a
    /// systemd credential (`$CREDENTIALS_DIRECTORY/locket`).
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
    /// [`Error::Io`] if the file cannot be read, and the errors of [`Credential::try_from`].
    #[cfg(unix)]
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = Zeroizing::new(fs_err::read(path.as_ref())?);
        Self::try_from(bytes.as_slice())
    }

    /// Returns the credential's encoding, zeroized on drop.
    ///
    /// The encoding holds the seed. It is the only way to write a credential.
    #[must_use]
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let persisted = Persisted {
            level: Cow::Borrowed(L::NAME),
            seed: Zeroizing::new(*self.seed.as_bytes()),
            contents: Cow::Borrowed(&self.contents),
        };
        Zeroizing::new(persisted.encode())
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

    /// Returns the ids of the store hosts when the credential was placed, the first leading the
    /// log then.
    #[must_use]
    pub fn stores(&self) -> &[Id<Host>] {
        &self.contents.stores
    }

    /// Returns the relay the locket declares, or `None` for a locket on n0's relays alone.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.contents.relay.as_ref()
    }

    /// Returns the credential of the same principal and locket on `relay`, the relay the locket
    /// now declares, or `None` for n0's relays alone.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
    /// let credential = Credential::new(&root, names.clone(), &[], None);
    /// let relay = "https://relay.example.org".parse()?;
    /// let moved = credential.with_relay(Some(relay));
    /// let minted = Credential::new(&root, names, &[], moved.relay().cloned());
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

    /// Returns the credential of the same principal and locket with `stores`, the store hosts'
    /// ids as its host now knows them.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
    /// let credential = Credential::new(&root, names, &[], None);
    /// let stores = [root.child(&"dev".parse()?).child(&"dev-4".parse()?).id()];
    /// let runner = credential.component(&"runner".parse()?).with_stores(stores.to_vec());
    /// assert_eq!(runner.stores(), stores);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn with_stores(self, stores: Vec<Id<Host>>) -> Self {
        Credential {
            contents: Contents {
                stores,
                ..self.contents
            },
            ..self
        }
    }
}

impl Credential<Host> {
    /// The credential's file on a NixOS host: [`Credential::NAME`] on the ESP, mounted at
    /// `/boot`.
    pub const PATH: &'static str = "/boot/locket";

    /// The credential's file on a Mac: [`Credential::NAME`] in the daemon's state directory,
    /// `/Library/Application Support/locket`.
    pub const DARWIN_PATH: &'static str = "/Library/Application Support/locket/locket";

    /// Mints the credential of host `names.host` in locket `names.locket` under `root`.
    ///
    /// The locket seed is `root`'s child `names.locket`, the host seed its child `names.host`.
    /// `stores` names the locket's store hosts, in order, and `relay` is the relay the locket
    /// declares.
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
    /// let credential = Credential::new(&root, names, &[], Some(relay));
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
    /// let credential = Credential::new(&locket, names, &[], None);
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn new(root: &Seed<Root>, names: Names, stores: &[Name], relay: Option<RelayUrl>) -> Self {
        let locket = root.child(&names.locket);
        let seed = locket.child(&names.host);
        Credential {
            seed,
            contents: Contents {
                locket: locket.id(),
                names,
                stores: stores
                    .iter()
                    .map(|store| locket.child(store).id())
                    .collect(),
                relay,
            },
        }
    }

    /// Derives the credential of this host's component `name`: the component's seed
    /// ([`Seed::component`]), with this credential's names, ids and relay.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let names = Names { locket: "dev".parse()?, host: "dev-3".parse()? };
    /// let host = Credential::new(&root, names, &[], None);
    /// let runner = host.component(&"runner".parse()?);
    /// assert_eq!(runner.seed().id(), host.seed().component(&"runner".parse()?).id());
    /// assert_eq!((runner.locket(), runner.stores()), (host.locket(), host.stores()));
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

    /// Decodes a credential from its encoding.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] if another version of locket wrote the bytes, [`Error::Decode`] if
    /// they are not the encoding of a credential, and [`Error::Level`] if they are another
    /// level's credential.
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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::fixture;

    fn name(text: &str) -> Name {
        text.parse().expect("a DNS label")
    }

    // Credentials framed by hand from seeds and ids computed by independent BLAKE3 and Ed25519
    // implementations: version, level, seed, names, locket id, the store hosts' ids, relay. The
    // host `dev-3` of `dev`, a store host, then its component `runner`, each with a relay and
    // without.
    const KNOWN: [&str; 4] = [
        "0004486f73748f822e972d5a922dba6b380b09421a67a7e2be286bdb2a5c6b77de446568cd54\
         03646576056465762d33\
         aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d\
         016f0d4018220de03bbe8c000c77140421d03098d1b7aab9039b92fccbbf136ac1\
         011a68747470733a2f2f72656c61792e6578616d706c652e6f72672f",
        "0004486f73748f822e972d5a922dba6b380b09421a67a7e2be286bdb2a5c6b77de446568cd54\
         03646576056465762d33\
         aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d\
         016f0d4018220de03bbe8c000c77140421d03098d1b7aab9039b92fccbbf136ac1\
         00",
        "0009436f6d706f6e656e7430210c3ce9c53ae5d8c73b2e5b8911c48251734cc690aa9fb55a5e204ddb5cd2\
         03646576056465762d33\
         aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d\
         016f0d4018220de03bbe8c000c77140421d03098d1b7aab9039b92fccbbf136ac1\
         011a68747470733a2f2f72656c61792e6578616d706c652e6f72672f",
        "0009436f6d706f6e656e7430210c3ce9c53ae5d8c73b2e5b8911c48251734cc690aa9fb55a5e204ddb5cd2\
         03646576056465762d33\
         aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d\
         016f0d4018220de03bbe8c000c77140421d03098d1b7aab9039b92fccbbf136ac1\
         00",
    ];

    // Offsets of the seed, after the version and the level, and of the locket's id, after the
    // seed and the two names.
    const SEED: usize = 1 + 5;
    const LOCKET_ID: usize = SEED + 32 + 4 + 6;

    // The credential of host `dev-3` in locket `dev` under the known-answer root.
    fn known(relay: Option<&str>) -> (Seed<Root>, Credential<Host>) {
        let root = fixture::known_root();
        let names = Names {
            locket: name("dev"),
            host: name("dev-3"),
        };
        let relay = relay.map(|relay| relay.parse().expect("a relay's URL"));
        let credential = Credential::new(&root, names, &[name("dev-3")], relay);
        (root, credential)
    }

    #[test]
    fn credential_matches_the_known_answer() {
        let relays = [Some("https://relay.example.org"), None];
        for (relay, bytes) in relays.into_iter().zip(&KNOWN[..2]) {
            let (root, credential) = known(relay);
            assert_eq!(hex::encode(&*credential.to_bytes()), *bytes);

            let bytes = Zeroizing::new(hex::decode(bytes).expect("the vector is hex"));
            let read = Credential::<Host>::try_from(bytes.as_slice()).expect("the vector decodes");
            let locket = root.child(&name("dev"));
            assert_eq!(read.seed().id(), locket.child(&name("dev-3")).id());
            assert_eq!(read.contents.names, credential.contents.names);
            assert_eq!(read.locket(), locket.id());
            assert_eq!(read.stores(), credential.stores());
            assert_eq!(read.relay(), credential.relay());
            assert_eq!(
                read.relay().map(|relay| relay.as_str()),
                relay.map(|_| "https://relay.example.org/")
            );
        }
    }

    // A component's credential is its host's with the component's seed, and reads as a
    // component's alone; a host's reads as a host's alone.
    #[test]
    fn component_credential_matches_the_known_answer() {
        let relays = [Some("https://relay.example.org"), None];
        for (relay, bytes) in relays.into_iter().zip(&KNOWN[2..]) {
            let (root, host) = known(relay);
            let component = host.component(&name("runner"));
            assert_eq!(hex::encode(&*component.to_bytes()), *bytes);
            let bytes = Zeroizing::new(hex::decode(bytes).expect("the vector is hex"));
            let read = Credential::<Component>::try_from(bytes.as_slice()).expect("the vector decodes");
            let expected = root
                .child(&name("dev"))
                .child(&name("dev-3"))
                .component(&name("runner"));
            assert_eq!(read.seed().id(), expected.id());
            assert_eq!(
                (read.locket(), read.stores()),
                (host.locket(), host.stores())
            );
            let refused = Credential::<Host>::try_from(bytes.as_slice());
            assert!(matches!(refused, Err(Error::Level { .. })), "{refused:?}");
            let refused = Credential::<Component>::try_from(host.to_bytes().as_slice());
            assert!(matches!(refused, Err(Error::Level { .. })), "{refused:?}");
        }
    }

    // Each host decodes its credential, as at boot, and opens its own sealed copy only.
    #[test]
    fn host_opens_its_own_copy_and_not_a_siblings() {
        let root = fixture::known_root();
        let locket = root.child(&name("dev"));
        let boot = |host: &str| {
            let names = Names {
                locket: name("dev"),
                host: name(host),
            };
            let minted = Credential::new(&root, names, &[], None);
            Credential::<Host>::try_from(minted.to_bytes().as_slice())
                .expect("the credential decodes")
        };
        let (three, four) = (boot("dev-3"), boot("dev-4"));

        let aad: &[&[u8]] = &[b"users/dyl/.netrc.secret", b"/home/dyl/.netrc"];
        let for_three = locket.child(&name("dev-3")).seal(aad, b"hunter2");
        let for_four = locket.child(&name("dev-4")).seal(aad, b"hunter3");

        let opened = three.seed().open(aad, &for_three).expect("its own copy");
        assert_eq!(*opened, b"hunter2");
        let opened = four.seed().open(aad, &for_four).expect("its own copy");
        assert_eq!(*opened, b"hunter3");
        assert!(matches!(
            three.seed().open(aad, &for_four),
            Err(Error::Open)
        ));
        assert!(matches!(
            four.seed().open(aad, &for_three),
            Err(Error::Open)
        ));
    }

    #[test]
    fn malformed_bytes_fail_to_decode() {
        let bytes = known(Some("https://relay.example.org")).1.to_bytes();
        let refused = |bytes: &[u8]| {
            matches!(
                Credential::<Host>::try_from(bytes),
                Err(Error::Decode { .. })
            )
        };

        // A locket name that is no DNS label: `dev` becomes `Dev`. The name's first byte
        // follows the version, the seed and the name's length.
        let mut uppercase = bytes.to_vec();
        uppercase[SEED + 32 + 1] = b'D';
        assert!(refused(&uppercase));
        // A locket id that is no ed25519 public key: y = 2 is off the curve.
        let mut off_curve = bytes.to_vec();
        off_curve[LOCKET_ID..LOCKET_ID + 32].fill(0);
        off_curve[LOCKET_ID] = 2;
        assert!(refused(&off_curve));
        // A relay that is no URL: its scheme's colon becomes a space.
        let mut relay = bytes.to_vec();
        relay[LOCKET_ID + 32 + 1 + 32 + 2 + "https".len()] = b' ';
        assert!(refused(&relay));
        // A credential cut short: its relay lacks its last byte.
        assert!(refused(&bytes[..bytes.len() - 1]));
    }

    #[test]
    fn read_returns_the_credential_in_a_file() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join(Credential::<Host>::NAME);
        let refusal = Credential::<Host>::read(&path).expect_err("no file");
        assert!(matches!(refusal, Error::Io(_)), "{refusal}");

        let credential = known(Some("https://relay.example.org")).1;
        std::fs::write(&path, &*credential.to_bytes()).expect("writing the credential");
        let read = Credential::<Host>::read(&path).expect("the credential");
        assert_eq!(read.to_bytes().as_slice(), credential.to_bytes().as_slice());
    }

    proptest! {
        #[test]
        fn credential_round_trips(
            root in any::<[u8; 32]>(),
            locket_name in fixture::name(),
            host in fixture::name(),
            relay in proptest::option::of("https://[a-z]{1,12}\\.example\\.org(:[1-9][0-9]{0,3})?"),
        ) {
            let root = fixture::seed::<Root>(root);
            let names = Names { locket: locket_name, host };
            let relay = relay.map(|relay| relay.parse().expect("a relay's URL"));
            let minted = Credential::new(&root, names, &[], relay);
            let bytes = minted.to_bytes();
            let read = Credential::<Host>::try_from(bytes.as_slice()).expect("the credential decodes");
            prop_assert_eq!(read.seed().id(), minted.seed().id());
            prop_assert_eq!(&read.contents.names, &minted.contents.names);
            prop_assert_eq!(read.locket(), minted.locket());
            prop_assert_eq!(read.stores(), minted.stores());
            prop_assert_eq!(read.relay(), minted.relay());
            prop_assert_eq!(&*read.to_bytes(), &*bytes);
        }
    }
}
