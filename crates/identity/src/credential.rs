//! [`Credential`]: a host's identity at boot, minted from the root seed, written into the host's
//! image, and read back from systemd's credentials directory at every boot. It is persisted as a
//! postcard enum whose variant is the version.

use std::env;
use std::ffi::OsString;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::{self, Format};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Cluster, Host, Root, Service};
use crate::name::Name;
use crate::seed::Seed;

/// A host's identity at boot: its seed, its names, the root's and the cluster's ids, and where the
/// log and object services are until its first closure arrives.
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
/// let log = cluster.child(&"dev-1".parse()?).child(&"log".parse()?).id();
/// let object = cluster.child(&"dev-2".parse()?).child(&"object".parse()?).id();
/// let credential = Credential::new(
///     &root,
///     Names { cluster: "dev".parse()?, host: "dev-3".parse()? },
///     Bootstrap { log, object: vec![object] },
/// );
///
/// let read = Credential::try_from(credential.to_bytes().as_slice())?;
/// assert_eq!(read.seed().id(), cluster.child(&"dev-3".parse()?).id());
/// assert_eq!(read.root(), root.id());
/// assert_eq!(read.cluster(), cluster.id());
/// assert_eq!(read.bootstrap().log, log);
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Debug)]
pub struct Credential {
    seed: Seed<Host>,
    names: Names,
    root: Id<Root>,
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

/// Where a host finds the log and object services until its first closure names them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Bootstrap {
    /// The log service's id.
    pub log: Id<Service>,
    /// The object services' ids, as the lock lists them. An empty list is valid: the lock
    /// decides which hosts serve objects.
    pub object: Vec<Id<Service>>,
}

/// A credential as written; the variant is the version.
#[derive(Serialize, Deserialize)]
enum Persisted {
    V1 {
        seed: Zeroizing<[u8; 32]>,
        names: Names,
        root: Id<Root>,
        cluster: Id<Cluster>,
        bootstrap: Bootstrap,
    },
}

impl Format for Persisted {
    const NAME: &'static str = "a credential";
    const LATEST: u32 = 1;
}

impl Credential {
    /// The credential's name: of its file at the root of a host's ESP, `/boot/belmont`, and of the
    /// credential systemd hands a unit from it, which [`Credential::from_boot`] reads at
    /// `$CREDENTIALS_DIRECTORY/belmont`.
    pub const NAME: &'static str = "belmont";

    /// Mints the credential of the host `names.host` in the cluster `names.cluster` under `root`.
    ///
    /// The cluster seed derives from `root` by `names.cluster` and the host seed from it by
    /// `names.host`. The credential carries the root's and the cluster's ids, and `names` and
    /// `bootstrap` as given.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Bootstrap, Credential, Names, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let cluster = root.child(&"dev".parse()?);
    /// let log = cluster.child(&"dev-1".parse()?).child(&"log".parse()?).id();
    /// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
    /// let credential = Credential::new(&root, names, Bootstrap { log, object: vec![] });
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
    /// let log = cluster.child(&"dev-1".parse()?).child(&"log".parse()?).id();
    /// let names = Names { cluster: "dev".parse()?, host: "dev-3".parse()? };
    /// let credential = Credential::new(&cluster, names, Bootstrap { log, object: vec![] });
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn new(root: &Seed<Root>, names: Names, bootstrap: Bootstrap) -> Self {
        let cluster = root.child(&names.cluster);
        Credential {
            seed: cluster.child(&names.host),
            root: root.id(),
            cluster: cluster.id(),
            names,
            bootstrap,
        }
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
    /// [`Error::CredentialsDirectory`] when the environment lacks `$CREDENTIALS_DIRECTORY`,
    /// [`Error::Io`] when the file fails to read, and whatever [`Credential::try_from`] refuses.
    pub fn from_boot() -> Result<Self> {
        Self::from_directory(env::var_os("CREDENTIALS_DIRECTORY"))
    }

    /// Reads the credential named [`Credential::NAME`] in `directory`.
    fn from_directory(directory: Option<OsString>) -> Result<Self> {
        let directory = directory.ok_or(Error::CredentialsDirectory)?;
        let bytes = Zeroizing::new(fs_err::read(Path::new(&directory).join(Self::NAME))?);
        Self::try_from(bytes.as_slice())
    }

    /// Returns the credential's encoding, in a buffer zeroized on drop.
    #[must_use]
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let persisted = Persisted::V1 {
            seed: Zeroizing::new(*self.seed.as_bytes()),
            names: self.names.clone(),
            root: self.root,
            cluster: self.cluster,
            bootstrap: self.bootstrap.clone(),
        };
        Zeroizing::new(encoding::encode(&persisted))
    }

    /// Returns the host's seed.
    #[must_use]
    pub fn seed(&self) -> &Seed<Host> {
        &self.seed
    }

    /// Returns the cluster's and the host's names.
    #[must_use]
    pub fn names(&self) -> &Names {
        &self.names
    }

    /// Returns the root's id, which signs every commit the cluster's builder deploys.
    #[must_use]
    pub fn root(&self) -> Id<Root> {
        self.root
    }

    /// Returns the cluster's id, which every host in the cluster admits.
    #[must_use]
    pub fn cluster(&self) -> Id<Cluster> {
        self.cluster
    }

    /// Returns where the log and object services are until the host's first closure.
    #[must_use]
    pub fn bootstrap(&self) -> &Bootstrap {
        &self.bootstrap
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
        let Persisted::V1 {
            seed,
            names,
            root,
            cluster,
            bootstrap,
        } = encoding::decode(bytes)?;
        Ok(Credential {
            seed: Seed::new(seed),
            names,
            root,
            cluster,
            bootstrap,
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

    // `Persisted::V1` framed by hand over seeds and ids from independent BLAKE3 and Ed25519
    // implementations: the version, the host seed, the names, the root's id, the cluster's id,
    // then the bootstrap's log id, object count and object id.
    const KNOWN: &str = "\
        00\
        017ff809cce0b0cfcb2ebd5f94d649e73813d45917df89ca7d3d394cc407d4a0\
        03646576\
        056465762d33\
        e363a3d92c287b33bfce2a155b479aa2e10465f429e6574a471948ece5630367\
        5f2d4837badfea62cebd55a4acdf3707868e8f20c058dbcf44707a0d3366c3ae\
        ba1aa8f78db207864800147a5b3a2c5e37175ba7a57b85b013dffb667b396fd4\
        01\
        2e3d8f5147f5cd65c7d59bf1b5a4e4dfff3500dae97f27be206d5cdbebed8655";

    // Where the cluster's id starts in `KNOWN`: after the version, the seed, the two names and
    // the root's id.
    const CLUSTER_ID: usize = 1 + 32 + 4 + 6 + 32;

    // The credential of host `dev-3` in cluster `dev` under the known-answer root, with the `log`
    // service on `dev-1` and the `object` service on `dev-2`.
    fn known() -> (Seed<Root>, Credential) {
        let root = fixture::known_root();
        let cluster = root.child(&name("dev"));
        let service = |host, service| cluster.child(&name(host)).child(&name(service)).id();
        let bootstrap = Bootstrap {
            log: service("dev-1", "log"),
            object: vec![service("dev-2", "object")],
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
        assert_eq!(read.root(), root.id());
        assert_eq!(read.cluster(), cluster.id());
        assert_eq!(read.bootstrap(), credential.bootstrap());
    }

    // Each host reads its credential back from bytes, as at boot, and opens the copy its cluster
    // sealed for it and no other.
    #[test]
    fn host_opens_its_own_copy_and_not_a_siblings() {
        let root = fixture::known_root();
        let cluster = root.child(&name("dev"));
        let log = cluster.child(&name("dev-1")).child(&name("log")).id();
        let boot = |host: &str| {
            let names = Names {
                cluster: name("dev"),
                host: name(host),
            };
            let bootstrap = Bootstrap {
                log,
                object: Vec::new(),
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
    fn unknown_version_is_refused_by_number() {
        let bytes = known().1.to_bytes();
        let newer = Zeroizing::new([&[0x01], &bytes[1..]].concat());
        let refusal = Credential::try_from(newer.as_slice()).expect_err("version 2");
        assert!(
            matches!(
                refusal,
                Error::Version {
                    found: 2,
                    latest: 1,
                    ..
                }
            ),
            "{refusal}"
        );
        assert_eq!(
            refusal.to_string(),
            "expected a credential of version 1 or older, found version 2"
        );
    }

    #[test]
    fn malformed_bytes_fail_to_decode() {
        let bytes = known().1.to_bytes();
        let refused =
            |bytes: &[u8]| matches!(Credential::try_from(bytes), Err(Error::Decode { .. }));

        // The version as a two-byte varint.
        assert!(refused(&[&[0x80, 0x00], &bytes[1..]].concat()));
        // Truncated, and extended.
        assert!(refused(&bytes[..bytes.len() - 1]));
        assert!(refused(&[bytes.as_slice(), &[0x00]].concat()));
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

    // `from_boot` reads through `from_directory`, given `$CREDENTIALS_DIRECTORY`.
    #[test]
    fn from_directory_reads_the_named_credential() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let refusal = Credential::from_directory(Some(dir.path().into())).expect_err("no file");
        assert!(matches!(refusal, Error::Io(_)), "{refusal}");

        let credential = known().1;
        std::fs::write(dir.path().join(Credential::NAME), &*credential.to_bytes())
            .expect("writing the credential");
        let read = Credential::from_directory(Some(dir.path().into())).expect("the credential");
        assert_eq!(read.to_bytes().as_slice(), credential.to_bytes().as_slice());

        let refusal = Credential::from_directory(None).expect_err("no directory");
        assert!(matches!(refusal, Error::CredentialsDirectory), "{refusal}");
    }

    proptest! {
        #[test]
        fn credential_round_trips(
            root in any::<[u8; 32]>(),
            cluster_name in fixture::name(),
            host in fixture::name(),
            log in fixture::id::<Service>(),
            object in vec(fixture::id::<Service>(), 0..4),
        ) {
            let root = fixture::seed::<Root>(root);
            let names = Names { cluster: cluster_name, host };
            let minted = Credential::new(&root, names, Bootstrap { log, object });
            let bytes = minted.to_bytes();
            let read = Credential::try_from(bytes.as_slice()).expect("the credential decodes");
            prop_assert_eq!(read.seed().id(), minted.seed().id());
            prop_assert_eq!(read.names(), minted.names());
            prop_assert_eq!(read.root(), root.id());
            prop_assert_eq!(read.cluster(), minted.cluster());
            prop_assert_eq!(read.bootstrap(), minted.bootstrap());
            prop_assert_eq!(&*read.to_bytes(), &*bytes);
        }
    }
}
