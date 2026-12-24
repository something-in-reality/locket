use std::fmt;
#[cfg(unix)]
use std::io::Write as _;
use std::marker::PhantomData;
use std::path::Path;

use iroh_base::{SecretKey, Signature};
use zeroize::Zeroizing;

use crate::error::{Error, Mnemonic, Result};
use crate::id::Id;
use crate::level::{Component, Host, Level, Parent, Root};
use crate::name::Name;
use crate::sealed::Sealed;

/// 32 secret bytes of a level, from which every key is derived. A seed is neither `Clone` nor
/// `Serialize`, and `Debug` writes its level alone.
pub struct Seed<L> {
    bytes: Zeroizing<[u8; 32]>,
    level: PhantomData<L>,
}

impl<L: Level> Seed<L> {
    pub(crate) fn new(bytes: Zeroizing<[u8; 32]>) -> Self {
        Seed {
            bytes,
            level: PhantomData,
        }
    }

    /// Returns the seed of 64 hexadecimal digits.
    pub fn from_hex(text: &str) -> Result<Self> {
        let mut bytes = Zeroizing::new([0; 32]);
        hex::decode_to_slice(text.trim_ascii(), bytes.as_mut_slice()).map_err(|_| Error::Hex)?;
        Ok(Seed::new(bytes))
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// Returns the ed25519 key of the seed, whose public half is its [`Id`].
    #[must_use]
    pub fn endpoint_key(&self) -> SecretKey {
        SecretKey::from_bytes(&derive(L::ENDPOINT_KEY, &[self.bytes.as_slice()]))
    }

    /// Returns the signature of `message` that the seed's id verifies ([`Id::verify`]).
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Signature {
        self.endpoint_key().sign(message)
    }

    #[must_use]
    pub fn id(&self) -> Id<L> {
        Id::new(self.endpoint_key().public())
    }

    /// Returns the seed's age identity, `AGE-SECRET-KEY-PQ-1…`, whose public half a file is sealed
    /// to.
    #[must_use]
    pub fn age_identity(&self) -> Zeroizing<String> {
        let level = L::ENDPOINT_KEY.as_bytes();
        let key: Zeroizing<[u8; 32]> = derive(AGE_IDENTITY, &[level, self.bytes.as_slice()]);
        let mut text = Zeroizing::new(String::with_capacity(AGE_IDENTITY_LEN));
        bech32::encode_upper_to_fmt::<bech32::Bech32, _>(&mut *text, AGE_PREFIX, key.as_slice())
            .expect("32 bytes are within the length of a Bech32 text");
        text
    }

    /// Returns the key that signs the tokens of the seed's principal.
    #[must_use]
    pub fn p256_key(&self) -> p256::ecdsa::SigningKey {
        self.p256(P256_KEY, &[])
    }

    /// Returns the P-256 key of `name`, such as that of a certificate.
    #[must_use]
    pub fn named_p256_key(&self, name: &str) -> p256::ecdsa::SigningKey {
        let length = (name.len() as u64).to_le_bytes();
        self.p256(NAMED_P256_KEY, &[&length, name.as_bytes()])
    }

    /// Returns the secret of the ed25519 key of `name`.
    #[must_use]
    pub fn named_ed25519_key(&self, name: &str) -> Zeroizing<[u8; 32]> {
        let level = L::ENDPOINT_KEY.as_bytes();
        derive(
            NAMED_ED25519_KEY,
            &[level, self.bytes.as_slice(), name.as_bytes()],
        )
    }

    /// Returns the password of `name`: 64 hexadecimal digits.
    #[must_use]
    pub fn password(&self, name: &str) -> Zeroizing<String> {
        use std::fmt::Write as _;

        let bytes: Zeroizing<[u8; 32]> = derive(PASSWORD, &[self.as_bytes(), name.as_bytes()]);
        let mut text = Zeroizing::new(String::with_capacity(2 * bytes.len()));
        for byte in bytes.iter() {
            write!(text, "{byte:02x}").expect("a string accepts every write");
        }
        text
    }

    /// Returns the secret `name` of `kind`.
    #[must_use]
    pub fn derive(&self, name: &str, kind: Kind) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(match kind {
            Kind::Ed25519 => self.named_ed25519_key(name).to_vec(),
            Kind::P256 => self.named_p256_key(name).to_bytes().to_vec(),
            Kind::Password => self.password(name).as_bytes().to_vec(),
        })
    }

    fn p256(&self, context: &'static str, material: &[&[u8]]) -> p256::ecdsa::SigningKey {
        let seed = [L::ENDPOINT_KEY.as_bytes(), self.bytes.as_slice()];
        scalar(context, &[seed.as_slice(), material].concat())
    }

    /// Returns `plaintext` sealed as `aad`, at most 126 parts, each apart. The same input gives the
    /// same bytes.
    #[must_use]
    pub fn seal(&self, aad: &[&[u8]], plaintext: &[u8]) -> Sealed {
        Sealed::seal(&self.sealing_key(), aad, plaintext)
    }

    /// Returns what was sealed as `aad`.
    pub fn open(&self, aad: &[&[u8]], sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        sealed.open(&self.sealing_key(), aad)
    }

    pub(crate) fn sealing_key(&self) -> Zeroizing<[u8; 64]> {
        derive(L::SEALING_KEY, &[self.bytes.as_slice()])
    }
}

impl<L: Parent> Seed<L> {
    #[must_use]
    pub fn child(&self, name: &Name) -> Seed<L::Child> {
        Seed::new(derive(L::CONTEXT, &[self.as_bytes(), name.as_bytes()]))
    }
}

// Every key, id and sealed value derives from these bytes.

const COMPONENT: &str = "locket 2026-12-04 unit seed";

const AGE_IDENTITY: &str = "locket 2026-12-25 age identity";

const P256_KEY: &str = "locket 2026-12-11 p256 key";

const NAMED_P256_KEY: &str = "locket 2026-12-12 named p256 key";

const NAMED_ED25519_KEY: &str = "locket 2026-12-22 named ed25519 key";

const PASSWORD: &str = "locket 2026-12-20 host secret";

/// Returns the first valid scalar of the curve derived from `material` and a byte that counts up
/// from 0.
pub(crate) fn scalar(context: &'static str, material: &[&[u8]]) -> p256::ecdsa::SigningKey {
    (0..=u8::MAX)
        .find_map(|round| {
            let round = [round];
            let derived: Zeroizing<[u8; 32]> =
                derive(context, &[material, &[round.as_slice()]].concat());
            p256::ecdsa::SigningKey::from_slice(derived.as_slice()).ok()
        })
        .expect("one of 256 derivations is a scalar of the curve")
}

const AGE_PREFIX: bech32::Hrp = bech32::Hrp::parse_unchecked("AGE-SECRET-KEY-PQ-");

/// The prefix and its `1`, 32 bytes in 52 letters, and 6 of checksum.
const AGE_IDENTITY_LEN: usize = 18 + 1 + 52 + 6;

/// What a named secret is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Ed25519,
    P256,
    Password,
}

impl Seed<Host> {
    /// Returns the seed of the component `name`, from which none of its host's keys is computed.
    #[must_use]
    pub fn component(&self, name: &Name) -> Seed<Component> {
        Seed::new(derive(COMPONENT, &[self.as_bytes(), name.as_bytes()]))
    }
}

/// The bytes of 24 words of at most 8 letters, and the spaces between them.
const WORDS: usize = 24 * 9 - 1;

impl Seed<Root> {
    /// Returns a seed from the operating system's random source.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = Zeroizing::new([0; 32]);
        getrandom::fill(bytes.as_mut_slice())
            .expect("the operating system's random source fills 32 bytes");
        Seed::new(bytes)
    }

    /// Generates a seed and writes it as [`Seed::write_new`].
    #[cfg(unix)]
    pub fn create_new(path: impl AsRef<Path>) -> Result<Self> {
        let seed = Self::generate();
        seed.write_new(path)?;
        Ok(seed)
    }

    /// Writes the seed to a new file at `path` that only its owner reads, as 64 hexadecimal digits,
    /// and waits until it is on the disk. An existing file is an error.
    #[cfg(unix)]
    pub fn write_new(&self, path: impl AsRef<Path>) -> Result<()> {
        use fs_err::os::unix::fs::OpenOptionsExt as _;

        let path = path.as_ref();
        let mut text = Zeroizing::new([b'\n'; 65]);
        hex::encode_to_slice(self.as_bytes(), &mut text[..64])
            .expect("32 bytes encode to 64 hex characters");
        let directory = match path.parent() {
            Some(directory) if !directory.as_os_str().is_empty() => directory,
            _ => Path::new("."),
        };
        fs_err::create_dir_all(directory)?;
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(text.as_slice())?;
        file.sync_all()?;
        fs_err::File::open(directory)?.sync_all()?;
        Ok(())
    }

    /// Returns the seed as 24 BIP-39 words, in a string that never grows, so that no copy of it is
    /// left behind.
    #[must_use]
    pub fn words(&self) -> Zeroizing<String> {
        let mnemonic = Zeroizing::new(
            bip39::Mnemonic::from_entropy(self.as_bytes())
                .expect("32 bytes are a BIP-39 entropy of 24 words"),
        );
        let mut words = Zeroizing::new(String::with_capacity(WORDS));
        for (index, word) in mnemonic.words().enumerate() {
            if index > 0 {
                words.push(' ');
            }
            words.push_str(word);
        }
        words
    }

    /// Returns the seed of 24 BIP-39 `words`.
    pub fn from_words(words: &str) -> Result<Self> {
        let found = words.split_ascii_whitespace().count();
        if found != 24 {
            return Err(Mnemonic::Count { found }.into());
        }
        let normalized =
            Zeroizing::new(words.split_ascii_whitespace().collect::<Vec<_>>().join(" "));
        let mnemonic = Zeroizing::new(
            bip39::Mnemonic::parse_in_normalized(bip39::Language::English, &normalized).map_err(
                |error| match error {
                    bip39::Error::UnknownWord(index) => Mnemonic::Unknown {
                        position: index + 1,
                    },
                    bip39::Error::InvalidChecksum => Mnemonic::Checksum,
                    bip39::Error::BadWordCount(_)
                    | bip39::Error::BadEntropyBitCount(_)
                    | bip39::Error::AmbiguousLanguages(_) => {
                        unreachable!("24 words of one language make 32 bytes of entropy")
                    }
                },
            )?,
        );
        let (entropy, length) = mnemonic.to_entropy_array();
        let entropy = Zeroizing::new(entropy);
        let mut bytes = Zeroizing::new([0; 32]);
        bytes.copy_from_slice(&entropy[..length]);
        Ok(Seed::new(bytes))
    }

    /// Reads the seed from the file at `path`.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let contents = Zeroizing::new(fs_err::read(path)?);
        let invalid = || Error::Seed {
            path: path.to_owned(),
        };
        let text = std::str::from_utf8(&contents).map_err(|_| invalid())?;
        Seed::from_hex(text).map_err(|_| invalid())
    }
}

impl<L: Level> fmt::Debug for Seed<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Seed<{}> {{ .. }}", L::NAME)
    }
}

/// Returns the BLAKE3 `derive_key` of `material`, joined.
fn derive<const N: usize>(context: &'static str, material: &[&[u8]]) -> Zeroizing<[u8; N]> {
    let mut hasher = Zeroizing::new(blake3::Hasher::new_derive_key(context));
    for part in material {
        hasher.update(part);
    }
    let mut output = Zeroizing::new([0; N]);
    Zeroizing::new(hasher.finalize_xof()).fill(output.as_mut_slice());
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_not_written_over_and_what_is_no_seed_is_not_shown() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("root.seed");
        std::fs::write(&path, "not a seed\n").expect("the file");
        let written = Seed::<Root>::generate().write_new(&path);
        assert!(written.is_err());
        assert_eq!(std::fs::read(&path).expect("the file"), b"not a seed\n");
        let refused = Seed::<Root>::read(&path).expect_err("no seed").to_string();
        assert!(!refused.contains("not a seed"), "{refused}");
    }
}
