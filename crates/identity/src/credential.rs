//! [`Credential`]: a host's identity at boot, minted from the root seed, written into the host's
//! image, and read back from systemd's credentials directory at every boot. Its bytes are a
//! [`Format`]: the host seed, the names and ids it carries and the cluster's relay, then the
//! cluster key's signature over the host's id and those contents.

use std::borrow::Cow;
use std::path::Path;

use iroh_base::{EndpointId, RelayUrl, Signature};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Cluster, Host, Root};
use crate::name::Name;
use crate::seed::Seed;

/// The context of a credential's signature: the bytes the cluster key's signed message begins
/// with, so the signature certifies a credential and nothing else.
const CERTIFICATE: &[u8] = b"belmont 2026-11-19 credential";

/// A host's identity at boot: its seed, its names, the cluster's id, the id of the host that holds
/// the log, which the host reads every other fact of the cluster from, and the relay the cluster
/// declares, through which the host first reaches it.
///
/// [`Credential::new`] mints a credential from the root seed, deriving the cluster seed from the
/// cluster's name and the host seed from the host's name, and signs the host's id and the
/// credential's contents with the cluster seed's endpoint key, as a certificate authority signs a
/// host key. `build::Image::stamp` writes [`Credential::to_bytes`] into the host's disk, and the
/// host reads it at every boot with [`Credential::read`], from where systemd hands it to the
/// host's unit.
///
/// A credential decodes only as a root minted it: [`Credential::try_from`] verifies the signature
/// against the cluster id the credential carries, so a seed, a name, an id or a relay changed
/// after minting is refused. The file itself is trusted as read, as a host's private key is: the
/// signature names which cluster minted it, and the ESP's permissions keep it.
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
    signature: Signature,
}

/// What a credential carries beside the host seed and the signature.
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

/// A credential as its format writes it: the seed's bytes, the contents, borrowed to encode, and
/// the signature.
#[derive(Serialize, Deserialize)]
struct Persisted<'a> {
    seed: Zeroizing<[u8; 32]>,
    contents: Cow<'a, Contents>,
    signature: Signature,
}

/// Version 4 keeps no version before: a version 3 credential carries no signature and names ids
/// its cluster's keys no longer derive.
impl Format for Persisted<'_> {
    const NAME: &'static str = "a credential";
    const VERSION: u32 = 4;
}

/// Returns the message a cluster key signs to certify `contents` for the host whose id is `host`:
/// [`CERTIFICATE`], the id's 32 bytes, then the contents' postcard encoding.
fn certified(host: Id<Host>, contents: &Contents) -> Vec<u8> {
    let contents =
        postcard::to_allocvec(contents).expect("postcard encodes a credential's contents");
    [CERTIFICATE, EndpointId::from(host).as_bytes(), &contents].concat()
}

impl Credential {
    /// The credential's name: of its file at the root of a host's ESP, `/boot/belmont`, and of the
    /// credential systemd hands a unit from it, which the host's process reads at
    /// `$CREDENTIALS_DIRECTORY/belmont`.
    pub const NAME: &'static str = "belmont";

    /// Mints the credential of the host `names.host` in the cluster `names.cluster` under `root`.
    ///
    /// The cluster seed derives from `root` by `names.cluster` and the host seed from it by
    /// `names.host`. The credential carries the cluster's id, `names`, `log`, the id of the host
    /// that holds the log, and `relay`, the relay the cluster declares, and the cluster seed signs
    /// them with the host's id.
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
        let seed = cluster.child(&names.host);
        let contents = Contents {
            cluster: cluster.id(),
            names,
            log,
            relay,
        };
        let signature = cluster
            .endpoint_key()
            .sign(&certified(seed.id(), &contents));
        Credential {
            seed,
            contents,
            signature,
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

    /// Returns the credential's encoding, in a buffer zeroized on drop.
    #[must_use]
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let persisted = Persisted {
            seed: Zeroizing::new(*self.seed.as_bytes()),
            contents: Cow::Borrowed(&self.contents),
            signature: self.signature,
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

    /// Decodes the bytes [`Credential::to_bytes`] writes, and verifies the cluster key's
    /// signature over the host seed's id and the contents.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the bytes declare a version other than this crate's,
    /// [`Error::Decode`] when they carry a name that breaks the DNS label grammar, an endpoint id
    /// off the ed25519 curve or a relay that is no URL, or differ from the encoding of the
    /// credential they decode to, and [`Error::Signature`] when the cluster whose id they carry
    /// signed other contents or another host's seed.
    fn try_from(bytes: &[u8]) -> Result<Self> {
        let Persisted {
            seed,
            contents,
            signature,
        } = Persisted::decode(bytes)?;
        let seed = Seed::new(seed);
        let contents = contents.into_owned();
        contents
            .cluster
            .verify_message(&certified(seed.id(), &contents), &signature)?;
        Ok(Credential {
            seed,
            contents,
            signature,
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

    // The credentials framed by hand over seeds, ids and signatures from independent BLAKE3 and
    // Ed25519 implementations: the version, the host seed, the names, the cluster's id, the id of
    // the log's host, the relay, then the cluster key's signature.
    const KNOWN: [&str; 2] = [
        "03017ff809cce0b0cfcb2ebd5f94d649e73813d45917df89ca7d3d394cc407d4a003646576056465762d33\
         208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b\
         9f0d2e549fc723b164b3c05c01a596407725b4ba9090fed7e96c1650be296f93\
         011a68747470733a2f2f72656c61792e6578616d706c652e6f72672f\
         d9347884e2ca4e2d20d3c6e63e30298ff0504ca1586ad9fbb413432064aaa7fe\
         8b8a4fc9482aff745d01667b4d0bf767e54930378a9e442acc4a1afc15c2cf07",
        "03017ff809cce0b0cfcb2ebd5f94d649e73813d45917df89ca7d3d394cc407d4a003646576056465762d33\
         208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b\
         9f0d2e549fc723b164b3c05c01a596407725b4ba9090fed7e96c1650be296f93\
         00\
         89b0e12b32bb1150a68abc87ae7870684b04e003f6f4c10412188a99234ac648\
         00272003dd7393b3ce7565450c4207e021a96d4617c6db8362c05ac331b73108",
    ];

    // Where the host seed starts in a credential, after the version, and where the cluster's id
    // starts: after the seed and the two names.
    const SEED: usize = 1;
    const CLUSTER_ID: usize = SEED + 32 + 4 + 6;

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

    // A credential whose seed, names, ids or relay changed after minting fails to verify: its
    // cluster's key signed other contents.
    #[test]
    fn credential_no_root_minted_is_refused() {
        let bytes = known(Some("https://relay.example.org")).1.to_bytes();
        let refused = |bytes: &[u8]| matches!(Credential::try_from(bytes), Err(Error::Signature));

        let mut seed = bytes.to_vec();
        seed[SEED..SEED + 32].fill(7);
        assert!(refused(&seed));
        let mut host = bytes.to_vec();
        host[SEED + 32 + 4 + 5] = b'4';
        assert!(refused(&host));
        let other = fixture::known_root()
            .child(&name("prod"))
            .endpoint_key()
            .public();
        let mut cluster = bytes.to_vec();
        cluster[CLUSTER_ID..CLUSTER_ID + 32].copy_from_slice(other.as_bytes());
        assert!(refused(&cluster));
        let mut relay = bytes.to_vec();
        relay[CLUSTER_ID + 64 + 2 + "https://".len()] = b's';
        assert!(refused(&relay));
        let mut signature = bytes.to_vec();
        *signature.last_mut().expect("a signature") ^= 1;
        assert!(matches!(
            Credential::try_from(signature.as_slice()),
            Err(Error::Signature | Error::Decode { .. })
        ));
    }

    // A version 3 credential, which carries no signature, is refused by number.
    #[test]
    fn credential_of_the_version_before_is_refused() {
        let mut bytes = known(None).1.to_bytes().to_vec();
        bytes[0] = 2;
        let refusal = Credential::try_from(bytes.as_slice()).expect_err("version 3");
        assert!(
            matches!(
                refusal,
                Error::Version {
                    found: 3,
                    expected: 4,
                    ..
                }
            ),
            "{refusal}"
        );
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
        // A credential cut short: its signature lacks its last byte.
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
