//! [`NarInfo`]: nix's description of a store object in a binary cache, the text of
//! `<hash part>.narinfo`, parsed and printed as nix reads and writes it; the fingerprint a
//! cache's key signs ([`NarInfo::sign`], [`NarInfo::verifies`]); the store's own registration of
//! a path, read with `nix-store --dump-db` ([`NarInfo::registrations`]); and the
//! [`Hash`](struct@Hash), [`Signature`] and [`CacheKey`] a narinfo names.
//!
//! A narinfo is a line `<key>: <value>` for each field, in the order nix writes them: `StorePath`,
//! `URL`, `Compression`, `FileHash`, `FileSize`, `NarHash`, `NarSize`, `References` (the base names
//! of the paths the object refers to, separated by spaces), `Deriver`, a `Sig` for each signature,
//! and `CA`. A key nix does not know is ignored, as nix ignores it.
//!
//! A signature is ed25519 over the fingerprint `1;<path>;<NAR hash>;<NAR size>;<references>`,
//! the references as store paths separated by commas. nix checks it against each key of its
//! `trusted-public-keys` before it adds an object that is not content-addressed.
//!
//! # Examples
//!
//! A narinfo prints as it parses, and a key signs it:
//!
//! ```
//! use schema::nix::narinfo::{CacheKey, NarInfo};
//!
//! let text = "\
//! StorePath: /nix/store/0c0xg1fp4f8wg2nfz3dnp5z7jd9ddx0m-hello-2.12.1
//! URL: nar/1pnpb9gdmjxzqhf85x1mdq4rjzbmwb555554rngm70492492sp5w.nar
//! Compression: none
//! NarHash: sha256:1pnpb9gdmjxzqhf85x1mdq4rjzbmwb555554rngm70492492sp5w
//! NarSize: 226560
//! References: 0c0xg1fp4f8wg2nfz3dnp5z7jd9ddx0m-hello-2.12.1
//! ";
//! let mut narinfo: NarInfo = text.parse()?;
//! assert_eq!(narinfo.to_string(), text);
//! let secret = [7; 32];
//! narinfo.sign("example-1", &secret);
//! assert!(narinfo.verifies(&CacheKey::of("example-1".to_owned(), &secret)));
//! # Ok::<(), schema::ParseError>(())
//! ```

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer as _, SigningKey, Verifier as _, VerifyingKey};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use super::{BASE32, BATCH, STORE, StorePath};
use crate::ParseError;

/// The SHA-256 digest of a NAR, written `sha256:<digest>` in nix's base-32 alphabet, as a narinfo
/// writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Hash(pub [u8; 32]);

/// The prefix of a hash in a narinfo, which names its algorithm.
const SHA256: &str = "sha256:";

/// The number of characters of nix's base-32 alphabet that write 32 bytes.
const BASE32_LENGTH: usize = 52;

impl Hash {
    /// Returns the digest in nix's base-32 alphabet, as a narinfo and the name of a NAR's file
    /// write it.
    #[must_use]
    pub fn base32(&self) -> String {
        let bytes = &self.0;
        (0..BASE32_LENGTH)
            .rev()
            .map(|n| {
                let (i, j) = (n * 5 / 8, n * 5 % 8);
                let low = u16::from(bytes[i]) >> j;
                let high = bytes
                    .get(i + 1)
                    .map_or(0, |&next| u16::from(next) << (8 - j));
                char::from(BASE32[usize::from((low | high) & 0x1f)])
            })
            .collect()
    }

    /// Parses a digest in nix's base-32 alphabet: 52 characters, the first being the most
    /// significant.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for a character outside the alphabet, another length, or a value
    /// of more than 256 bits.
    pub fn from_base32(text: &str) -> Result<Hash, ParseError> {
        let invalid = || ParseError::new("a SHA-256 digest in nix's base-32 alphabet", text);
        if text.len() != BASE32_LENGTH {
            return Err(invalid());
        }
        let mut bytes = [0_u8; 32];
        for (n, character) in text.bytes().rev().enumerate() {
            let digit = BASE32
                .iter()
                .position(|&c| c == character)
                .ok_or_else(invalid)?;
            let digit = u16::try_from(digit).map_err(|_| invalid())?;
            let (i, j) = (n * 5 / 8, n * 5 % 8);
            let shifted = digit << j;
            bytes[i] |= u8::try_from(shifted & 0xff).map_err(|_| invalid())?;
            let carried = u8::try_from(shifted >> 8).map_err(|_| invalid())?;
            match bytes.get_mut(i + 1) {
                Some(next) => *next |= carried,
                None if carried != 0 => return Err(invalid()),
                None => {}
            }
        }
        Ok(Hash(bytes))
    }

    /// Parses a digest of 64 hexadecimal digits, as `nix-store --dump-db` writes it.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for any other text.
    pub fn from_base16(text: &str) -> Result<Hash, ParseError> {
        let invalid = || ParseError::new("a SHA-256 digest of 64 hexadecimal digits", text);
        if text.len() != 64 {
            return Err(invalid());
        }
        let mut bytes = [0_u8; 32];
        for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
        }
        Ok(Hash(bytes))
    }
}

impl fmt::Display for Hash {
    /// Writes `sha256:` and the digest in nix's base-32 alphabet.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SHA256}{}", self.base32())
    }
}

impl FromStr for Hash {
    type Err = ParseError;

    /// Parses `sha256:` and a digest in nix's base-32 alphabet.
    fn from_str(s: &str) -> Result<Hash, ParseError> {
        let digest = s
            .strip_prefix(SHA256)
            .ok_or_else(|| ParseError::new("a hash: `sha256:<digest>`", s))?;
        Hash::from_base32(digest)
    }
}

/// Returns whether `name` names a key: it is not empty, and has no `:` and no whitespace.
fn named(name: &str) -> bool {
    !name.is_empty() && !name.contains(':') && !name.contains(char::is_whitespace)
}

/// Returns `encoded`, base64 with padding, as `N` bytes.
fn decoded<const N: usize>(encoded: &str) -> Option<[u8; N]> {
    STANDARD.decode(encoded).ok()?.try_into().ok()
}

/// The public key of a binary cache, written `<name>:<key>` with the key's 32 bytes in base64, as
/// nix's `trusted-public-keys` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct CacheKey {
    /// The key's name, which each signature by the key names.
    pub name: String,
    /// The ed25519 public key.
    pub key: [u8; 32],
}

impl CacheKey {
    /// Returns the public key, named `name`, of the ed25519 key whose secret is `secret`.
    #[must_use]
    pub fn of(name: String, secret: &[u8; 32]) -> CacheKey {
        let key = SigningKey::from_bytes(secret).verifying_key().to_bytes();
        CacheKey { name, key }
    }
}

impl fmt::Display for CacheKey {
    /// Writes `<name>:<key>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.name, STANDARD.encode(self.key))
    }
}

impl FromStr for CacheKey {
    type Err = ParseError;

    /// Parses `<name>:<key>`.
    fn from_str(s: &str) -> Result<CacheKey, ParseError> {
        let parsed = s.split_once(':').and_then(|(name, key)| {
            let key = decoded(key)?;
            named(name).then(|| CacheKey {
                name: name.to_owned(),
                key,
            })
        });
        parsed.ok_or_else(|| ParseError::new("a cache's key: `<name>:<base64>`", s))
    }
}

/// A signature of a narinfo's fingerprint, written `<key name>:<signature>` with the
/// signature's 64 bytes in base64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// The name of the key that signed.
    pub key: String,
    /// The ed25519 signature.
    pub bytes: [u8; 64],
}

impl fmt::Display for Signature {
    /// Writes `<key name>:<signature>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.key, STANDARD.encode(self.bytes))
    }
}

impl FromStr for Signature {
    type Err = ParseError;

    /// Parses `<key name>:<signature>`.
    fn from_str(s: &str) -> Result<Signature, ParseError> {
        let parsed = s.split_once(':').and_then(|(key, bytes)| {
            let bytes = decoded(bytes)?;
            named(key).then(|| Signature {
                key: key.to_owned(),
                bytes,
            })
        });
        parsed.ok_or_else(|| ParseError::new("a signature: `<key name>:<base64>`", s))
    }
}

/// A store object as a binary cache describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarInfo {
    /// The store path.
    pub path: StorePath,
    /// The location of the file of its NAR, relative to the cache.
    pub url: String,
    /// The compression of the file: `none`, `xz`, `zstd` or another nix names.
    pub compression: String,
    /// The hash of the file, which nix need not be told for an uncompressed NAR.
    pub file_hash: Option<Hash>,
    /// The size of the file, in bytes.
    pub file_size: Option<u64>,
    /// The hash of the NAR.
    pub nar_hash: Hash,
    /// The size of the NAR, in bytes.
    pub nar_size: u64,
    /// The paths the object refers to, which may include its own.
    pub references: BTreeSet<StorePath>,
    /// The derivation that built the object, where the store knows it.
    pub deriver: Option<StorePath>,
    /// The signatures of the narinfo's fingerprint.
    pub signatures: Vec<Signature>,
    /// The object's content address, where it is content-addressed, as nix writes it.
    pub ca: Option<String>,
}

/// The compression of a NAR written whole.
const NONE: &str = "none";

/// The compression nix assumes of a narinfo that names none.
const BZIP2: &str = "bzip2";

/// The deriver nix writes for a store object whose derivation it does not know.
const UNKNOWN_DERIVER: &str = "unknown-deriver";

impl NarInfo {
    /// Returns the narinfo of the store object at `path` whose NAR is uncompressed, at
    /// `nar/<NAR hash>.nar`, with no signature.
    #[must_use]
    pub fn uncompressed(
        path: StorePath,
        nar_hash: Hash,
        nar_size: u64,
        references: BTreeSet<StorePath>,
        deriver: Option<StorePath>,
    ) -> NarInfo {
        NarInfo {
            path,
            url: NarInfo::file(&nar_hash),
            compression: NONE.to_owned(),
            file_hash: None,
            file_size: None,
            nar_hash,
            nar_size,
            references,
            deriver,
            signatures: Vec::new(),
            ca: None,
        }
    }

    /// Returns the location, relative to a cache, of the uncompressed NAR whose hash is
    /// `nar_hash`: `nar/<NAR hash>.nar`.
    #[must_use]
    pub fn file(nar_hash: &Hash) -> String {
        format!("nar/{}.nar", nar_hash.base32())
    }

    /// Returns the name of the narinfo's file in a cache: `<hash part>.narinfo`.
    #[must_use]
    pub fn name(&self) -> String {
        format!("{}.narinfo", self.path.hash_part())
    }

    /// Returns the fingerprint that a cache's key signs:
    /// `1;<path>;<NAR hash>;<NAR size>;<references>`, the references as store paths separated by
    /// commas.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let references: Vec<&str> = self.references.iter().map(StorePath::as_str).collect();
        format!(
            "1;{};{};{};{}",
            self.path,
            self.nar_hash,
            self.nar_size,
            references.join(",")
        )
    }

    /// Adds the signature of the fingerprint by the ed25519 key whose secret is `secret`, named
    /// `name`.
    pub fn sign(&mut self, name: &str, secret: &[u8; 32]) {
        let signed = SigningKey::from_bytes(secret).sign(self.fingerprint().as_bytes());
        self.signatures.push(Signature {
            key: name.to_owned(),
            bytes: signed.to_bytes(),
        });
    }

    /// Returns whether a signature named as `key` is a valid signature of the fingerprint by
    /// `key`.
    #[must_use]
    pub fn verifies(&self, key: &CacheKey) -> bool {
        let Ok(verifying) = VerifyingKey::from_bytes(&key.key) else {
            return false;
        };
        let fingerprint = self.fingerprint();
        let signature = |signature: &&Signature| signature.key == key.name;
        self.signatures.iter().filter(signature).any(|signature| {
            let signature = ed25519_dalek::Signature::from_bytes(&signature.bytes);
            verifying.verify(fingerprint.as_bytes(), &signature).is_ok()
        })
    }

    /// Returns the narinfo of each of `paths` as a store registers it: the narinfo of its
    /// uncompressed NAR, with no signature. `dump` runs `nix-store` with the arguments it is
    /// given, `--dump-db` and at most [`BATCH`] of the paths, and returns what it prints.
    ///
    /// # Errors
    ///
    /// Returns the first error of `dump`, and [`ParseError`], converted, if what it prints does
    /// not parse.
    pub async fn registrations<E: From<ParseError>>(
        paths: &[StorePath],
        mut dump: impl AsyncFnMut(Vec<String>) -> Result<Vec<u8>, E>,
    ) -> Result<Vec<NarInfo>, E> {
        let mut registered = Vec::with_capacity(paths.len());
        for batch in paths.chunks(BATCH) {
            let paths = batch.iter().map(ToString::to_string);
            let arguments = std::iter::once("--dump-db".to_owned()).chain(paths);
            let printed = dump(arguments.collect()).await?;
            registered.extend(NarInfo::registered(&String::from_utf8_lossy(&printed))?);
        }
        Ok(registered)
    }

    /// Parses the store's registration of each path, as `nix-store --dump-db <path>...` prints
    /// it, as the narinfo of its uncompressed NAR: for each path, a line each for the path, its
    /// NAR hash in hexadecimal, its NAR size, its deriver (empty where the store knows none), and
    /// the number of its references, then a line for each reference.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for text of any other form.
    pub(crate) fn registered(text: &str) -> Result<Vec<NarInfo>, ParseError> {
        let mut lines = text.lines();
        let mut parsed = Vec::new();
        while let Some(path) = lines.next() {
            let mut line = |what: &'static str| {
                lines
                    .next()
                    .ok_or_else(|| ParseError::new(what, "the end of the registration"))
            };
            let path: StorePath = path.parse()?;
            let nar_hash = Hash::from_base16(line("a NAR hash")?)?;
            let nar_size = number(line("a NAR size")?)?;
            let deriver = Some(line("a deriver")?).filter(|deriver| !deriver.is_empty());
            let deriver = deriver.map(str::parse).transpose()?;
            let count = number(line("a number of references")?)?;
            let references = (0..count)
                .map(|_| line("a reference")?.parse())
                .collect::<Result<_, _>>()?;
            parsed.push(NarInfo::uncompressed(
                path, nar_hash, nar_size, references, deriver,
            ));
        }
        Ok(parsed)
    }
}

/// Parses a decimal number.
fn number(text: &str) -> Result<u64, ParseError> {
    text.parse()
        .map_err(|error| ParseError::new("a number", text).with_source(error))
}

impl fmt::Display for NarInfo {
    /// Writes the narinfo as nix writes it, a line for each field it has.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "StorePath: {}", self.path)?;
        writeln!(f, "URL: {}", self.url)?;
        writeln!(f, "Compression: {}", self.compression)?;
        if let Some(hash) = &self.file_hash {
            writeln!(f, "FileHash: {hash}")?;
        }
        if let Some(size) = self.file_size {
            writeln!(f, "FileSize: {size}")?;
        }
        writeln!(f, "NarHash: {}", self.nar_hash)?;
        writeln!(f, "NarSize: {}", self.nar_size)?;
        let references: Vec<&str> = self.references.iter().map(base_name).collect();
        writeln!(f, "References: {}", references.join(" "))?;
        if let Some(deriver) = &self.deriver {
            writeln!(f, "Deriver: {}", base_name(deriver))?;
        }
        for signature in &self.signatures {
            writeln!(f, "Sig: {signature}")?;
        }
        if let Some(ca) = &self.ca {
            writeln!(f, "CA: {ca}")?;
        }
        Ok(())
    }
}

/// Returns the base name of `path`: `<hash part>-<name>`.
fn base_name(path: &StorePath) -> &str {
    &path.as_str()[STORE.len() + 1..]
}

/// Parses the base name of a store path.
fn based(name: &str) -> Result<StorePath, ParseError> {
    format!("{STORE}/{name}").parse()
}

impl FromStr for NarInfo {
    type Err = ParseError;

    /// Parses a narinfo: a line `<key>: <value>` for each field. `StorePath`, `URL`, `NarHash`
    /// and `NarSize` are required; `Compression` is `bzip2` where it is missing, as nix reads
    /// it.
    fn from_str(s: &str) -> Result<NarInfo, ParseError> {
        let mut path = None;
        let mut url = None;
        let mut compression = None;
        let (mut file_hash, mut file_size) = (None, None);
        let (mut nar_hash, mut nar_size) = (None, None);
        let mut references = BTreeSet::new();
        let mut deriver = None;
        let mut signatures = Vec::new();
        let mut ca = None;
        for line in s.lines().filter(|line| !line.is_empty()) {
            let (key, value) = line
                .split_once(':')
                .map(|(key, value)| (key, value.strip_prefix(' ').unwrap_or(value)))
                .ok_or_else(|| ParseError::new("a line `<key>: <value>`", line))?;
            match key {
                "StorePath" => path = Some(value.parse()?),
                "URL" => url = Some(value.to_owned()),
                "Compression" => compression = Some(value.to_owned()),
                "FileHash" => file_hash = Some(value.parse()?),
                "FileSize" => file_size = Some(number(value)?),
                "NarHash" => nar_hash = Some(value.parse()?),
                "NarSize" => nar_size = Some(number(value)?),
                "References" => {
                    references = (value.split(' ').filter(|name| !name.is_empty()))
                        .map(based)
                        .collect::<Result<_, _>>()?;
                }
                "Deriver" if value == UNKNOWN_DERIVER => deriver = None,
                "Deriver" => deriver = Some(based(value)?),
                "Sig" => signatures.push(value.parse()?),
                "CA" => ca = Some(value.to_owned()),
                _ => {}
            }
        }
        let missing = |key: &'static str| ParseError::new(key, "a narinfo without it");
        Ok(NarInfo {
            path: path.ok_or_else(|| missing("StorePath"))?,
            url: url.ok_or_else(|| missing("URL"))?,
            compression: compression.unwrap_or_else(|| BZIP2.to_owned()),
            file_hash,
            file_size,
            nar_hash: nar_hash.ok_or_else(|| missing("NarHash"))?,
            nar_size: nar_size.ok_or_else(|| missing("NarSize"))?,
            references,
            deriver,
            signatures,
            ca,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// A narinfo of cache.nixos.org, as it serves it.
    const NIXOS: &str = include_str!("glibc.narinfo");

    /// The registration of the same path in a store, as `nix-store --dump-db` prints it.
    const REGISTRATION: &str = include_str!("glibc.registration");

    /// cache.nixos.org's key, as nix's default `trusted-public-keys` lists it.
    const NIXOS_KEY: &str = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";

    #[test]
    fn a_narinfo_of_nixs_own_cache_prints_as_it_parses_and_verifies_under_its_key() {
        let narinfo: NarInfo = NIXOS.parse().expect("cache.nixos.org's narinfo parses");
        assert_eq!(narinfo.to_string(), NIXOS);
        let key: CacheKey = NIXOS_KEY.parse().expect("cache.nixos.org's key parses");
        assert_eq!(key.to_string(), NIXOS_KEY);
        assert!(narinfo.verifies(&key));
        let other = CacheKey::of(key.name.clone(), &[7; 32]);
        assert!(!narinfo.verifies(&other));
    }

    #[test]
    fn a_registration_has_the_fingerprint_nixs_cache_signed() {
        let [registered] = <[NarInfo; 1]>::try_from(
            NarInfo::registered(REGISTRATION).expect("the registration parses"),
        )
        .expect("one path");
        let served: NarInfo = NIXOS.parse().expect("cache.nixos.org's narinfo parses");
        assert_eq!(registered.fingerprint(), served.fingerprint());
        assert_eq!(registered.url, NarInfo::file(&served.nar_hash));
        let key: CacheKey = NIXOS_KEY.parse().expect("cache.nixos.org's key parses");
        let signed = NarInfo {
            signatures: served.signatures,
            ..registered
        };
        assert!(signed.verifies(&key));
    }

    #[test]
    fn the_registrations_of_more_paths_than_a_batch_are_read_by_one_command_per_batch() {
        let paths: Vec<StorePath> = (0..=BATCH)
            .map(|path| {
                let path = format!("/nix/store/0c0xg1fp4f8wg2nfz3dnp5z7jd9ddx0m-{path}");
                path.parse().expect("a store path")
            })
            .collect();
        let mut dumped = Vec::new();
        let dump = async |arguments: Vec<String>| {
            dumped.push(arguments);
            Ok::<_, ParseError>(Vec::new())
        };
        let registered = futures::executor::block_on(NarInfo::registrations(&paths, dump));
        assert_eq!(registered.expect("no registration").len(), 0);
        let sizes: Vec<usize> = dumped.iter().map(Vec::len).collect();
        assert_eq!(sizes, [BATCH + 1, 2]);
        assert!(dumped.iter().all(|arguments| arguments[0] == "--dump-db"));
    }

    #[test]
    fn a_signature_by_a_key_verifies_under_that_key_alone() {
        let mut narinfo: NarInfo = NIXOS.parse().expect("cache.nixos.org's narinfo parses");
        narinfo.signatures.clear();
        narinfo.sign("laptop", &[1; 32]);
        assert!(narinfo.verifies(&CacheKey::of("laptop".to_owned(), &[1; 32])));
        assert!(!narinfo.verifies(&CacheKey::of("laptop".to_owned(), &[2; 32])));
        assert!(!narinfo.verifies(&CacheKey::of("guest".to_owned(), &[1; 32])));
        narinfo.nar_size += 1;
        assert!(!narinfo.verifies(&CacheKey::of("laptop".to_owned(), &[1; 32])));
    }

    #[test]
    fn a_narinfo_without_a_required_field_is_refused() {
        for key in ["StorePath", "URL", "NarHash", "NarSize"] {
            let text: String = (NIXOS.lines())
                .filter(|line| !line.starts_with(&format!("{key}:")))
                .map(|line| format!("{line}\n"))
                .collect();
            assert!(text.parse::<NarInfo>().is_err(), "{key}");
        }
    }

    /// Returns narinfos of any field values nix can write.
    fn narinfos() -> impl Strategy<Value = NarInfo> {
        let signature = (
            "[a-z0-9.-]{1,12}",
            prop::array::uniform32(any::<u8>()),
            prop::array::uniform32(any::<u8>()),
        )
            .prop_map(|(key, low, high)| {
                let mut bytes = [0; 64];
                bytes[..32].copy_from_slice(&low);
                bytes[32..].copy_from_slice(&high);
                Signature { key, bytes }
            });
        let fields = (
            any::<StorePath>(),
            "nar/[a-z0-9]{1,52}\\.nar(\\.xz|\\.zst)?",
            "none|xz|zstd|bzip2",
            any::<Option<Hash>>(),
            any::<Option<u64>>(),
            any::<Hash>(),
            any::<u64>(),
        );
        let rest = (
            prop::collection::btree_set(any::<StorePath>(), 0..4),
            any::<Option<StorePath>>(),
            prop::collection::vec(signature, 0..3),
            prop::option::of("(text|fixed):(r:)?sha256:[0-9a-z]{52}"),
        );
        (fields, rest).prop_map(
            |(
                (path, url, compression, file_hash, file_size, nar_hash, nar_size),
                (references, deriver, signatures, ca),
            )| NarInfo {
                path,
                url,
                compression,
                file_hash,
                file_size,
                nar_hash,
                nar_size,
                references,
                deriver,
                signatures,
                ca,
            },
        )
    }

    proptest! {
        #[test]
        fn a_narinfo_parses_as_it_prints(narinfo in narinfos()) {
            prop_assert_eq!(narinfo.to_string().parse::<NarInfo>().ok(), Some(narinfo));
        }

        #[test]
        fn a_hash_parses_as_it_prints(hash in any::<Hash>()) {
            prop_assert_eq!(hash.to_string().parse::<Hash>().ok(), Some(hash));
        }
    }

    #[test]
    fn a_hash_in_hexadecimal_is_the_same_hash_in_nixs_base_32() {
        let hex = "bc5c2d12118980539fcda49452cae2757d99096e35f4821cc4bfcbda5e5ad7de";
        let hash = Hash::from_base16(hex).expect("64 hexadecimal digits");
        let written = "1pnpb9gdmjxzqhf85x1mdq4rjzbmwb555554rngm70492492sp5w";
        assert_eq!(hash.base32(), written);
        assert_eq!(Hash::from_base32(written).ok(), Some(hash));
        let over = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";
        assert!(Hash::from_base32(over).is_err());
    }
}
