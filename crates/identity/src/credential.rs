//! [`Credential`]: a host's identity at boot, minted from the root seed, written into the host's
//! image, and read back from systemd's credentials directory at every boot. Its bytes are a
//! [`Format`]: the host seed, then the names and ids it carries.

use std::borrow::Cow;
use std::env;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Cluster, Host, Root};
use crate::name::Name;
use crate::seed::Seed;
use iroh_base::EndpointId;

/// A host's identity at boot: its seed, its names, the cluster's id, and the bootstrap topology it
/// uses until it has read a `Declaration`.
///
/// [`Credential::new`] mints a credential from the root seed, deriving the cluster seed from the
/// cluster's name and the host seed from the host's name. `build::Image::stamp` writes
/// [`Credential::to_bytes`] into the host's disk, and the host reads it at every boot with
/// [`Credential::from_boot`].
///
/// # Examples
///
/// ```
/// use identity::{Bootstrap, Credential, Names, Root, Seed};
///
/// let root = Seed::<Root>::generate();
/// let cluster = root.child(&"dev".parse()?);
/// let log = cluster.child(&"dev-1".parse()?).id();
/// let object = cluster.child(&"dev-2".parse()?).id();
/// let operators = cluster.operator_keys().map(|key| key.public()).to_vec();
/// let credential = Credential::new(
///     &root,
///     Names { cluster: "dev".parse()?, host: "dev-3".parse()? },
///     Bootstrap { log, object: vec![object], operators },
/// );
///
/// let read = Credential::try_from(credential.to_bytes().as_slice())?;
/// assert_eq!(read.seed().id(), cluster.child(&"dev-3".parse()?).id());
/// assert_eq!(read.cluster(), cluster.id());
/// assert_eq!(read.bootstrap(), credential.bootstrap());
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
    bootstrap: Bootstrap,
}

/// The names a credential carries.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Names {
    /// The cluster's name, under which the root seed derives the cluster seed.
    pub cluster: Name,
    /// The host's name, under which the cluster seed derives the host seed.
    pub host: Name,
}

/// The bootstrap topology: the hosts that hold the log and object roles, and the operator's
/// endpoints, which a host uses until it has read a `Declaration`. A host admits these endpoints,
/// and the log's host admits the operator's first `Declaration`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Bootstrap {
    /// The id of the host that holds the log.
    pub log: Id<Host>,
    /// The ids of the hosts that hold objects, in the order of their ids.
    pub object: Vec<Id<Host>>,
    /// The operator's endpoint ids, in the order
    /// [`Seed::operator_keys`](crate::Seed::operator_keys) derives them.
    pub operators: Vec<EndpointId>,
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
    /// credential systemd hands a unit from it, which [`Credential::from_boot`] reads at
    /// `$CREDENTIALS_DIRECTORY/belmont`.
    pub const NAME: &'static str = "belmont";

    /// Mints the credential of the host `names.host` in the cluster `names.cluster` under `root`.
    ///
    /// The cluster seed derives from `root` by `names.cluster` and the host seed from it by
    /// `names.host`. The credential carries the cluster's id, and `names` and `bootstrap` as given.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Bootstrap, Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let cluster = root.child(&"dev".parse()?);
    /// let log = cluster.child(&"dev-1".parse()?).id();
    /// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
    /// let bootstrap = Bootstrap { log, object: vec![], operators: vec![] };
    /// let credential = Credential::new(&root, names, bootstrap);
    /// assert_eq!(credential.cluster(), cluster.id());
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// Minting from a cluster seed fails to compile:
    ///
    /// ```compile_fail,E0308
    /// use identity::{Bootstrap, Credential, Names, Root, Seed};
    ///
    /// let cluster = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let log = cluster.child(&"dev-1".parse()?).id();
    /// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
    /// let bootstrap = Bootstrap { log, object: vec![], operators: vec![] };
    /// let credential = Credential::new(&cluster, names, bootstrap);
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn new(root: &Seed<Root>, names: Names, bootstrap: Bootstrap) -> Self {
        let cluster = root.child(&names.cluster);
        Credential {
            seed: cluster.child(&names.host),
            contents: Contents {
                cluster: cluster.id(),
                names,
                bootstrap,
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

    /// Returns the cluster's and the host's names.
    #[must_use]
    pub fn names(&self) -> &Names {
        &self.contents.names
    }

    /// Returns the cluster's id.
    #[must_use]
    pub fn cluster(&self) -> Id<Cluster> {
        self.contents.cluster
    }

    /// Returns the bootstrap topology, which the host uses until it has read a `Declaration`.
    #[must_use]
    pub fn bootstrap(&self) -> &Bootstrap {
        &self.contents.bootstrap
    }
}

impl TryFrom<&[u8]> for Credential {
    type Error = Error;

    /// Decodes the bytes [`Credential::to_bytes`] writes.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the bytes declare a version newer than this crate reads, and
    /// [`Error::Decode`] when they carry a name that breaks the DNS label grammar or an endpoint
    /// id off the ed25519 curve, or differ from the encoding of the credential they decode to.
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
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;
    use crate::fixture;

    fn name(text: &str) -> Name {
        text.parse().expect("a DNS label")
    }

    // The credential framed by hand over seeds and ids from independent BLAKE3 and Ed25519
    // implementations: the version, the host seed, the names, the cluster's id, then the
    // bootstrap's log host, object host count and object host, and operator count and each
    // operator's endpoint id.
    const KNOWN: &str = "\
        00\
        017ff809cce0b0cfcb2ebd5f94d649e73813d45917df89ca7d3d394cc407d4a0\
        03646576\
        056465762d33\
        5f2d4837badfea62cebd55a4acdf3707868e8f20c058dbcf44707a0d3366c3ae\
        ea89a47ef73552e5389fee4424ca365eea48300a302ce1234beaa2c29a9e7596\
        01\
        0e8eebffd90a9ee9ebf78cd93be7b3ddefb372be0a918f416636dde9e5ff165c\
        10\
        d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7\
        2ce6e3fd73a61de108a16fc07a6f419d9df2df6c41dc6a37877e84dc0edea5e6\
        0dfb047ae4a003be610ca0b93e38893eea0b19db6cdea8a7baafbcab216a8fb8\
        de738b5f98d083688cc45bddaa8f753b6acedff75e91303b0431962ae4c92e32\
        b7eafe433e6ccf07bd1adb2d53f88ec11fd999a1e00a2084c802e46b29299bd4\
        aeec6c3e0521753203ab41f0b962da89163c584fae5d33d1f16de5d3babfb4c8\
        afedbd299db7d2fdf1a6d3c1538f15e378b67b40b2aef5ae63eeba57def3eb5a\
        2d749714bdc37a03e6a778159f169582e6a7439840c34c6589c419d73b19fdc0\
        de1fcea2027dfe1bbaff25f2548ee2d969027d757f655287f6405e0f7dd37f41\
        288a68e2d3932d8346a92c71b2e5f9f97198abf7fd888cacf9b129f9ca7447c9\
        5e2b64548cacf354551d359f6780b9cfcfbfda671030b5e7879730c692d40433\
        1a486428f024c818bbadade3db92b7366291f843994f6ecba23c5b59313fba06\
        9f76b90a788a487433651d787ea929c5bd46236f9b73e18c80822ff53a8db102\
        bbea6d4e1aba81005d808f106eda3149db25289cdb032e426096ab48fc448101\
        648b32bacd3b01354cc3e70ff81e8742ef93a59b271ffd24182774e90bc7c03b\
        330d8ad16ab6a0cc98b5968c529f16c81627e54673e5fc599c89913c0672625d";

    // Where the cluster's id starts in `KNOWN`: after the version, the seed and the two names.
    const CLUSTER_ID: usize = 1 + 32 + 4 + 6;

    // The credential of host `dev-3` in cluster `dev` under the known-answer root, with the log on
    // `dev-1`, objects on `dev-2`, and the cluster's operator endpoints.
    fn known() -> (Seed<Root>, Credential) {
        let root = fixture::known_root();
        let cluster = root.child(&name("dev"));
        let host = |host| cluster.child(&name(host)).id();
        let bootstrap = Bootstrap {
            log: host("dev-1"),
            object: vec![host("dev-2")],
            operators: cluster.operator_keys().map(|key| key.public()).to_vec(),
        };
        let names = Names {
            cluster: name("dev"),
            host: name("dev-3"),
        };
        let credential = Credential::new(&root, names, bootstrap);
        (root, credential)
    }

    #[test]
    fn credential_matches_the_known_answer() {
        let (root, credential) = known();
        assert_eq!(hex::encode(&*credential.to_bytes()), KNOWN);

        let bytes = Zeroizing::new(hex::decode(KNOWN).expect("the vector is hex"));
        let read = Credential::try_from(bytes.as_slice()).expect("the vector decodes");
        let cluster = root.child(&name("dev"));
        assert_eq!(read.seed().id(), cluster.child(&name("dev-3")).id());
        assert_eq!(read.names(), credential.names());
        assert_eq!(read.cluster(), cluster.id());
        assert_eq!(read.bootstrap(), credential.bootstrap());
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
            let bootstrap = Bootstrap {
                log,
                object: Vec::new(),
                operators: Vec::new(),
            };
            let minted = Credential::new(&root, names, bootstrap);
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
        let bytes = known().1.to_bytes();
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
    }

    #[test]
    fn read_returns_the_credential_in_a_file() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join(Credential::NAME);
        let refusal = Credential::read(&path).expect_err("no file");
        assert!(matches!(refusal, Error::Io(_)), "{refusal}");

        let credential = known().1;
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
            object in vec(fixture::id::<Host>(), 0..4),
            operators in vec(fixture::id::<Cluster>(), 0..4),
        ) {
            let operators = operators.into_iter().map(EndpointId::from).collect();
            let root = fixture::seed::<Root>(root);
            let names = Names { cluster: cluster_name, host };
            let minted = Credential::new(&root, names, Bootstrap { log, object, operators });
            let bytes = minted.to_bytes();
            let read = Credential::try_from(bytes.as_slice()).expect("the credential decodes");
            prop_assert_eq!(read.seed().id(), minted.seed().id());
            prop_assert_eq!(read.names(), minted.names());
            prop_assert_eq!(read.cluster(), minted.cluster());
            prop_assert_eq!(read.bootstrap(), minted.bootstrap());
            prop_assert_eq!(&*read.to_bytes(), &*bytes);
        }
    }
}
