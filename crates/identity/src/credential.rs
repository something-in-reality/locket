//! [`Credential`]: a host's identity at boot, minted from the root seed, written into the host's
//! image, and read back from systemd's credentials directory at every boot. Its bytes are a
//! [`Format`]: the host seed, then the names and ids it carries and the cluster's relay.

use std::borrow::Cow;
use std::path::Path;

use iroh_base::RelayUrl;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Cluster, Host, Log, Root};
use crate::name::Name;
use crate::seed::Seed;

/// A host's identity at boot: its seed, its names, the cluster's id, the log's id, which the host
/// reads every other fact of the cluster from, and the relay the cluster declares, through which
/// the host first reaches it.
///
/// [`Credential::new`] mints a credential from the root seed, deriving the cluster seed from the
/// cluster's name and the host seed from the host's name: only the root derives a host's seed.
/// The log's id is the id of the log's own seed ([`Seed::log`]), which the cluster's seed derives
/// apart from any host, so a credential is unchanged when the log moves to another host. A
/// credential written before the log had a seed of its own has the same encoding, its log's id
/// that of the host that held the log; `belmont apply` rewrites it.
/// `build::Image::stamp` writes [`Credential::to_bytes`] into the host's disk, and the host reads
/// it at every boot with [`Credential::read`], from where systemd hands it to the host's unit.
///
/// A credential is trusted as read, as an SSH host key is: whoever can write a host's ESP holds
/// that host.
///
/// # Examples
///
/// ```
/// use identity::{Credential, Names, Root, Seed};
///
/// let root = Seed::<Root>::generate();
/// let cluster = root.child(&"dev".parse()?);
/// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
/// let credential = Credential::new(&root, names, None);
///
/// let read = Credential::try_from(credential.to_bytes().as_slice())?;
/// assert_eq!(read.seed().id(), cluster.child(&"dev-3".parse()?).id());
/// assert_eq!(read.cluster(), cluster.id());
/// assert_eq!(read.log(), cluster.log().id());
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
    log: Id<Log>,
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
}

impl Credential {
    /// The credential's name: of its file at the root of a host's ESP, `/boot/belmont`, and of the
    /// credential systemd hands a unit from it, which the host's process reads at
    /// `$CREDENTIALS_DIRECTORY/belmont`.
    pub const NAME: &'static str = "belmont";

    /// Mints the credential of the host `names.host` in the cluster `names.cluster` under `root`.
    ///
    /// The cluster seed derives from `root` by `names.cluster` and the host seed from it by
    /// `names.host`. The credential carries the cluster's id, `names`, the log's id, which the
    /// cluster seed derives ([`Seed::log`]), and `relay`, the relay the cluster declares.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let cluster = root.child(&"dev".parse()?);
    /// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
    /// let relay = "https://relay.example.org".parse()?;
    /// let credential = Credential::new(&root, names, Some(relay));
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
    /// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
    /// let credential = Credential::new(&cluster, names, None);
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn new(root: &Seed<Root>, names: Names, relay: Option<RelayUrl>) -> Self {
        let cluster = root.child(&names.cluster);
        let seed = cluster.child(&names.host);
        Credential {
            seed,
            contents: Contents {
                cluster: cluster.id(),
                names,
                log: cluster.log().id(),
                relay,
            },
        }
    }

    /// Reads the credential in the file at `path`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use identity::Credential;
    ///
    /// let credential = Credential::read("/run/credentials/belmont.service/belmont")?;
    /// let endpoint_key = credential.seed().endpoint_key();
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file fails to read, and whatever [`Credential::try_from`] refuses.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = Zeroizing::new(fs_err::read(path.as_ref())?);
        Self::try_from(bytes.as_slice())
    }

    /// Returns the credential's encoding, its [`Format`], in a buffer zeroized on drop: the
    /// encoding holds the host's seed, so the credential has no serde of its own and this is the
    /// one way to write it.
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

    /// Returns the names of the cluster and of the host.
    #[must_use]
    pub fn names(&self) -> &Names {
        &self.contents.names
    }

    /// Returns the cluster's id.
    #[must_use]
    pub fn cluster(&self) -> Id<Cluster> {
        self.contents.cluster
    }

    /// Returns the log's id, which the host dials the log at.
    #[must_use]
    pub fn log(&self) -> Id<Log> {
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

    /// Decodes the bytes [`Credential::to_bytes`] writes.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the bytes declare a version other than this crate's, and
    /// [`Error::Decode`] when they carry a name that breaks the DNS label grammar, an endpoint id
    /// off the ed25519 curve or a relay that is no URL, or differ from the encoding of the
    /// credential they decode to.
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

    // The credentials framed by hand over seeds and ids from independent BLAKE3 and
    // Ed25519 implementations: the version, the host seed, the names, the cluster's id, the log's
    // id, then the relay.
    const KNOWN: [&str; 2] = [
        "00017ff809cce0b0cfcb2ebd5f94d649e73813d45917df89ca7d3d394cc407d4a003646576056465762d33\
         208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b\
         faeb64af5f1ca46a1dd03b87b0493da8a7b5b29d04f81cc060c0420134ce758b\
         011a68747470733a2f2f72656c61792e6578616d706c652e6f72672f",
        "00017ff809cce0b0cfcb2ebd5f94d649e73813d45917df89ca7d3d394cc407d4a003646576056465762d33\
         208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b\
         faeb64af5f1ca46a1dd03b87b0493da8a7b5b29d04f81cc060c0420134ce758b\
         00",
    ];

    // Where the host seed starts in a credential, after the version, and where the cluster's id
    // starts: after the seed and the two names.
    const SEED: usize = 1;
    const CLUSTER_ID: usize = SEED + 32 + 4 + 6;

    // The credential of `KNOWN`'s host, with no relay, as a belmont wrote it before the log had a
    // seed of its own: its log's id is that of `dev-1`, the host that held the log.
    const HOST_LOG: &str = "00017ff809cce0b0cfcb2ebd5f94d649e73813d45917df89ca7d3d394cc407d4a003646576056465762d33\
         208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b\
         9f0d2e549fc723b164b3c05c01a596407725b4ba9090fed7e96c1650be296f93\
         00";

    // The credential of host `dev-3` in cluster `dev` under the known-answer root, with the relay
    // `relay`.
    fn known(relay: Option<&str>) -> (Seed<Root>, Credential) {
        let root = fixture::known_root();
        let names = Names {
            cluster: name("dev"),
            host: name("dev-3"),
        };
        let relay = relay.map(|relay| relay.parse().expect("a relay's URL"));
        let credential = Credential::new(&root, names, relay);
        (root, credential)
    }

    // A credential that names the host that held the log reads as one that names the log: the
    // same encoding, with another id, which differs from the one `new` mints.
    #[test]
    fn credential_naming_the_log_host_reads() {
        let bytes = Zeroizing::new(hex::decode(HOST_LOG).expect("the vector is hex"));
        let read = Credential::try_from(bytes.as_slice()).expect("the vector decodes");
        let (root, minted) = known(None);
        let host = root.child(&name("dev")).child(&name("dev-1")).id();
        assert_eq!(read.log().as_bytes(), host.as_bytes());
        assert_eq!(read.seed().id(), minted.seed().id());
        assert_ne!(&*read.to_bytes(), &*minted.to_bytes());
    }

    #[test]
    fn credential_matches_the_known_answer() {
        for (relay, bytes) in [Some("https://relay.example.org"), None]
            .into_iter()
            .zip(KNOWN)
        {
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

    // Each host reads its credential back from bytes, as at boot, and opens the copy its cluster
    // sealed for it and no other.
    #[test]
    fn host_opens_its_own_copy_and_not_a_siblings() {
        let root = fixture::known_root();
        let cluster = root.child(&name("dev"));
        let boot = |host: &str| {
            let names = Names {
                cluster: name("dev"),
                host: name(host),
            };
            let minted = Credential::new(&root, names, None);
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
        uppercase[SEED + 32 + 1] = b'D';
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
        // A credential cut short: its relay lacks its last byte.
        assert!(refused(&bytes[..bytes.len() - 1]));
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
            relay in proptest::option::of("https://[a-z]{1,12}\\.example\\.org(:[1-9][0-9]{0,3})?"),
        ) {
            let root = fixture::seed::<Root>(root);
            let names = Names { cluster: cluster_name, host };
            let relay = relay.map(|relay| relay.parse().expect("a relay's URL"));
            let minted = Credential::new(&root, names, relay);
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
