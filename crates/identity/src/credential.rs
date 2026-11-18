//! [`Credential`]: a host's identity at boot, minted from the root seed, written into the host's
//! image, and read back from systemd's credentials directory at every boot. Its bytes are a
//! [`Format`]: the host seed, then the names and ids it carries and the cluster's relay.

use std::borrow::Cow;
use std::env;
use std::path::Path;

use iroh_base::RelayUrl;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Cluster, Host, Root};
use crate::name::Name;
use crate::seed::Seed;

/// A host's identity at boot: its seed, its names, the cluster's id, the id of the host that holds
/// the log, which the host reads every other fact of the cluster from, and the relay the cluster
/// declares, through which the host first reaches it.
///
/// [`Credential::new`] mints a credential from the root seed, deriving the cluster seed from the
/// cluster's name and the host seed from the host's name. `build::Image::stamp` writes
/// [`Credential::to_bytes`] into the host's disk, and the host reads it at every boot with
/// [`Credential::from_boot`].
///
/// # Examples
///
/// ```
/// use identity::{Credential, Names, Root, Seed};
///
/// let root = Seed::<Root>::generate();
/// let cluster = root.child(&"dev".parse()?);
/// let log = cluster.child(&"dev-1".parse()?).id();
/// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
/// let credential = Credential::new(&root, names, log, None);
///
/// let read = Credential::try_from(credential.to_bytes().as_slice())?;
/// assert_eq!(read.seed().id(), cluster.child(&"dev-3".parse()?).id());
/// assert_eq!(read.cluster(), cluster.id());
/// assert_eq!(read.log(), log);
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Debug)]
pub struct Credential {
    seed: Seed<Host>,
    contents: Contents,
}

/// What a credential carries beside the host seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Contents {
    names: Names,
    cluster: Id<Cluster>,
    log: Id<Host>,
    relay: Option<RelayUrl>,
}

/// The names a credential carries.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Names {
    /// The cluster's name, under which the root seed derives the cluster seed.
    pub cluster: Name,
    /// The host's name, under which the cluster seed derives the host seed.
    pub host: Name,
}

/// A credential as its format writes it: the seed's bytes, then the contents, borrowed to encode.
#[derive(Serialize, Deserialize)]
struct Persisted<'a> {
    seed: Zeroizing<[u8; 32]>,
    contents: Cow<'a, Contents>,
}

impl Format for Persisted<'_> {
    const NAME: &'static str = "a credential";
    const VERSION: u32 = 3;

    fn encode_previous(&self) -> Vec<u8> {
        let previous = v2::Persisted {
            seed: self.seed.clone(),
            contents: v2::Contents {
                names: self.contents.names.clone(),
                cluster: self.contents.cluster,
                log: self.contents.log,
            },
        };
        previous.encode()
    }

    fn decode_previous(bytes: &[u8]) -> Result<Self> {
        let v2::Persisted { seed, contents } = v2::Persisted::decode(bytes)?;
        let contents = Contents {
            names: contents.names,
            cluster: contents.cluster,
            log: contents.log,
            relay: None,
        };
        Ok(Persisted {
            seed,
            contents: Cow::Owned(contents),
        })
    }
}

/// The credential's format at version 2, which holds no relay: a version 2 credential reads as
/// one of a cluster that declares none.
mod v2 {
    use serde::{Deserialize, Serialize};
    use zeroize::Zeroizing;

    use super::Names;
    use crate::encoding::Format;
    use crate::id::Id;
    use crate::level::{Cluster, Host};

    /// A version 2 credential as its format writes it.
    #[derive(Serialize, Deserialize)]
    pub(super) struct Persisted {
        pub(super) seed: Zeroizing<[u8; 32]>,
        pub(super) contents: Contents,
    }

    /// What a version 2 credential carries beside the host seed.
    #[derive(Serialize, Deserialize)]
    pub(super) struct Contents {
        pub(super) names: Names,
        pub(super) cluster: Id<Cluster>,
        pub(super) log: Id<Host>,
    }

    impl Format for Persisted {
        const NAME: &'static str = "a credential";
        const VERSION: u32 = 2;
    }
}

impl Credential {
    /// The credential's name: of its file at the root of a host's ESP, `/boot/belmont`, and of the
    /// credential systemd hands a unit from it, which [`Credential::from_boot`] reads at
    /// `$CREDENTIALS_DIRECTORY/belmont`.
    pub const NAME: &'static str = "belmont";

    /// Mints the credential of the host `names.host` in the cluster `names.cluster` under `root`.
    ///
    /// The cluster seed derives from `root` by `names.cluster` and the host seed from it by
    /// `names.host`. The credential carries the cluster's id, `names`, `log`, the id of the host
    /// that holds the log, and `relay`, the relay the cluster declares.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let cluster = root.child(&"dev".parse()?);
    /// let log = cluster.child(&"dev-1".parse()?).id();
    /// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
    /// let relay = "https://relay.example.org".parse()?;
    /// let credential = Credential::new(&root, names, log, Some(relay));
    /// assert_eq!(credential.cluster(), cluster.id());
    /// let relay = credential.relay().map(|relay| relay.as_str());
    /// assert_eq!(relay, Some("https://relay.example.org/"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// Minting from a cluster seed fails to compile:
    ///
    /// ```compile_fail,E0308
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let cluster = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let log = cluster.child(&"dev-1".parse()?).id();
    /// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
    /// let credential = Credential::new(&cluster, names, log, None);
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn new(root: &Seed<Root>, names: Names, log: Id<Host>, relay: Option<RelayUrl>) -> Self {
        let cluster = root.child(&names.cluster);
        Credential {
            seed: cluster.child(&names.host),
            contents: Contents {
                cluster: cluster.id(),
                names,
                log,
                relay,
            },
        }
    }

    /// Reads the credential in the file at `path`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file fails to read, and whatever [`Credential::try_from`] refuses.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = Zeroizing::new(fs_err::read(path.as_ref())?);
        Self::try_from(bytes.as_slice())
    }

    /// Reads the credential systemd hands this process, at `$CREDENTIALS_DIRECTORY/belmont`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use identity::Credential;
    ///
    /// let credential = Credential::from_boot()?;
    /// let endpoint_key = credential.seed().endpoint_key();
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::CredentialsDirectory`] when the environment lacks `$CREDENTIALS_DIRECTORY`, and
    /// whatever [`Credential::read`] refuses.
    pub fn from_boot() -> Result<Self> {
        let directory = env::var_os("CREDENTIALS_DIRECTORY").ok_or(Error::CredentialsDirectory)?;
        Self::read(Path::new(&directory).join(Self::NAME))
    }

    /// Returns the credential's encoding, in a buffer zeroized on drop.
    #[must_use]
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let persisted = Persisted {
            seed: Zeroizing::new(*self.seed.as_bytes()),
            contents: Cow::Borrowed(&self.contents),
        };
        Zeroizing::new(persisted.encode())
    }

    /// Returns the host's seed.
    #[must_use]
    pub fn seed(&self) -> &Seed<Host> {
        &self.seed
    }

    /// Returns the cluster's id.
    #[must_use]
    pub fn cluster(&self) -> Id<Cluster> {
        self.contents.cluster
    }

    /// Returns the id of the host that holds the log.
    #[must_use]
    pub fn log(&self) -> Id<Host> {
        self.contents.log
    }

    /// Returns the relay the cluster declares, or `None` for a cluster on n0's relays.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.contents.relay.as_ref()
    }
}

impl TryFrom<&[u8]> for Credential {
    type Error = Error;

    /// Decodes the bytes [`Credential::to_bytes`] writes, and those of the version before, which
    /// holds no relay.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the bytes declare a version other than this crate's and the one
    /// before, and [`Error::Decode`] when they carry a name that breaks the DNS label grammar, an
    /// endpoint id off the ed25519 curve or a relay that is no URL, or differ from the encoding
    /// of the credential they decode to.
    fn try_from(bytes: &[u8]) -> Result<Self> {
        let Persisted { seed, contents } = Persisted::decode(bytes)?;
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

    // The version 2 credential framed by hand over seeds and ids from independent BLAKE3 and
    // Ed25519 implementations: the version, the host seed, the names, the cluster's id, then the
    // id of the log's host.
    const KNOWN_V2: &str = "\
        01\
        017ff809cce0b0cfcb2ebd5f94d649e73813d45917df89ca7d3d394cc407d4a0\
        03646576\
        056465762d33\
        5f2d4837badfea62cebd55a4acdf3707868e8f20c058dbcf44707a0d3366c3ae\
        ea89a47ef73552e5389fee4424ca365eea48300a302ce1234beaa2c29a9e7596";

    // The relay `https://relay.example.org/` as version 3 ends with it: present, its length, its
    // text.
    const RELAY: &str = "011a68747470733a2f2f72656c61792e6578616d706c652e6f72672f";

    // The version 3 credential: version 2's fields under its own version, then `relay`.
    fn known_bytes(relay: &str) -> String {
        format!("02{}{relay}", &KNOWN_V2[2..])
    }

    // Where the cluster's id starts in a credential: after the version, the seed and the two
    // names.
    const CLUSTER_ID: usize = 1 + 32 + 4 + 6;

    // The credential of host `dev-3` in cluster `dev` under the known-answer root, with the log on
    // `dev-1` and the relay `relay`.
    fn known(relay: Option<&str>) -> (Seed<Root>, Credential) {
        let root = fixture::known_root();
        let log = root.child(&name("dev")).child(&name("dev-1")).id();
        let names = Names {
            cluster: name("dev"),
            host: name("dev-3"),
        };
        let relay = relay.map(|relay| relay.parse().expect("a relay's URL"));
        let credential = Credential::new(&root, names, log, relay);
        (root, credential)
    }

    #[test]
    fn credential_matches_the_known_answer() {
        for (relay, bytes) in [
            (Some("https://relay.example.org"), known_bytes(RELAY)),
            (None, known_bytes("00")),
        ] {
            let (root, credential) = known(relay);
            assert_eq!(hex::encode(&*credential.to_bytes()), bytes);

            let bytes = Zeroizing::new(hex::decode(bytes).expect("the vector is hex"));
            let read = Credential::try_from(bytes.as_slice()).expect("the vector decodes");
            let cluster = root.child(&name("dev"));
            assert_eq!(read.seed().id(), cluster.child(&name("dev-3")).id());
            assert_eq!(read.contents.names, credential.contents.names);
            assert_eq!(read.cluster(), cluster.id());
            assert_eq!(read.log(), credential.log());
            assert_eq!(read.relay(), credential.relay());
            assert_eq!(
                read.relay().map(|relay| relay.as_str()),
                relay.map(|_| "https://relay.example.org/")
            );
        }
    }

    // A version 2 credential, as a host imaged by the belmont before holds it, reads as the
    // credential of a cluster that declares no relay, and a credential's version before is those
    // bytes.
    #[test]
    fn credential_of_the_version_before_is_the_known_answer() {
        let bytes = Zeroizing::new(hex::decode(KNOWN_V2).expect("the vector is hex"));
        let read = Credential::try_from(bytes.as_slice()).expect("the vector decodes");
        let (_, credential) = known(None);
        assert_eq!(read.to_bytes().as_slice(), credential.to_bytes().as_slice());

        let (_, credential) = known(Some("https://relay.example.org"));
        let persisted = Persisted {
            seed: Zeroizing::new(*credential.seed.as_bytes()),
            contents: Cow::Borrowed(&credential.contents),
        };
        let previous = Zeroizing::new(persisted.encode_previous());
        assert_eq!(hex::encode(&*previous), KNOWN_V2);
    }

    // Each host reads its credential back from bytes, as at boot, and opens the copy its cluster
    // sealed for it and no other.
    #[test]
    fn host_opens_its_own_copy_and_not_a_siblings() {
        let root = fixture::known_root();
        let cluster = root.child(&name("dev"));
        let log = cluster.child(&name("dev-1")).id();
        let boot = |host: &str| {
            let names = Names {
                cluster: name("dev"),
                host: name(host),
            };
            let minted = Credential::new(&root, names, log, None);
            Credential::try_from(minted.to_bytes().as_slice()).expect("the credential decodes")
        };
        let (three, four) = (boot("dev-3"), boot("dev-4"));

        let aad: &[&[u8]] = &[b"users/dyl/.netrc.secret", b"/home/dyl/.netrc"];
        let for_three = cluster.child(&name("dev-3")).seal(aad, b"hunter2");
        let for_four = cluster.child(&name("dev-4")).seal(aad, b"hunter3");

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
        let refused =
            |bytes: &[u8]| matches!(Credential::try_from(bytes), Err(Error::Decode { .. }));

        // A cluster name that is no DNS label: `dev` becomes `Dev`. The name's first byte
        // follows the version, the seed and the name's length.
        let mut uppercase = bytes.to_vec();
        uppercase[1 + 32 + 1] = b'D';
        assert!(refused(&uppercase));
        // A cluster id that is no ed25519 public key: y = 2 is off the curve.
        let mut off_curve = bytes.to_vec();
        off_curve[CLUSTER_ID..CLUSTER_ID + 32].fill(0);
        off_curve[CLUSTER_ID] = 2;
        assert!(refused(&off_curve));
        // A relay that is no URL: its scheme's colon becomes a space.
        let mut relay = bytes.to_vec();
        relay[CLUSTER_ID + 64 + 2 + "https".len()] = b' ';
        assert!(refused(&relay));
        // A relay other than the text its URL writes: the path's `/` is cut, with the length.
        let mut cut = bytes[..bytes.len() - 1].to_vec();
        cut[CLUSTER_ID + 64 + 1] -= 1;
        assert!(refused(&cut));
    }

    #[test]
    fn read_returns_the_credential_in_a_file() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join(Credential::NAME);
        let refusal = Credential::read(&path).expect_err("no file");
        assert!(matches!(refusal, Error::Io(_)), "{refusal}");

        let credential = known(Some("https://relay.example.org")).1;
        std::fs::write(&path, &*credential.to_bytes()).expect("writing the credential");
        let read = Credential::read(&path).expect("the credential");
        assert_eq!(read.to_bytes().as_slice(), credential.to_bytes().as_slice());
    }

    proptest! {
        #[test]
        fn credential_round_trips(
            root in any::<[u8; 32]>(),
            cluster_name in fixture::name(),
            host in fixture::name(),
            log in fixture::id::<Host>(),
            relay in proptest::option::of("https://[a-z]{1,12}\\.example\\.org(:[1-9][0-9]{0,3})?"),
        ) {
            let root = fixture::seed::<Root>(root);
            let names = Names { cluster: cluster_name, host };
            let relay = relay.map(|relay| relay.parse().expect("a relay's URL"));
            let minted = Credential::new(&root, names, log, relay);
            let bytes = minted.to_bytes();
            let read = Credential::try_from(bytes.as_slice()).expect("the credential decodes");
            prop_assert_eq!(read.seed().id(), minted.seed().id());
            prop_assert_eq!(&read.contents.names, &minted.contents.names);
            prop_assert_eq!(read.cluster(), minted.cluster());
            prop_assert_eq!(read.log(), minted.log());
            prop_assert_eq!(read.relay(), minted.relay());
            prop_assert_eq!(&*read.to_bytes(), &*bytes);
        }
    }
}
