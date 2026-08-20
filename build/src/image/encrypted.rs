//! systemd's encrypted credential file, as the ESP carries it. The ESP is
//! untrusted, so systemd imports its credentials into the encrypted store
//! alone and drops anything there it cannot decrypt; this module writes what
//! a host with no TPM2 can carry — null-key AES-256-GCM, integrity without
//! confidentiality, the identity in the clear that sealing to a TPM2 would
//! cover.

use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

/// `CRED_AES256_GCM_BY_NULL`: the key id that tells systemd to open this
/// with the fixed key, and to refuse it on a machine that has a TPM2 and
/// `SecureBoot` — where a credential anyone could have written is a
/// credential nobody should trust.
const NULL: [u8; 16] = [
    0x05, 0x84, 0x69, 0xda, 0xf6, 0xf5, 0x43, 0x24, 0x80, 0x05, 0x49, 0xda, 0x0f, 0x8e, 0xa2, 0xfb,
];

/// The cipher, as systemd's header states it and its reader checks it:
/// AES-256, GCM's one-byte block, a twelve-byte IV and a sixteen-byte tag.
const KEY: usize = 32;
const BLOCK: usize = 1;
const IV: usize = 12;
const TAG: usize = 16;

/// `USEC_INFINITY` in both timestamp fields: the credential is as old and as
/// current as the image it is written into. Assembly has no clock a first boot could
/// meaningfully compare against, and a real reading would make one host
/// assemble to two disks.
const ALWAYS: u64 = u64::MAX;

/// The column `systemd-creds encrypt` wraps its base64 at.
const COLUMNS: usize = 79;

/// Returns a credential file: `payload` under `name`, as
/// `/loader/credentials/` has to carry it.
///
/// `name` is what systemd validates against the file's stem, so it is what
/// the unit's `LoadCredentialEncrypted=` asks for.
///
/// The format is systemd v257's `src/shared/creds-util.c` —
/// `encrypt_credential_and_warn`, `struct encrypted_credential_header`,
/// `struct metadata_credential_header`, and the `CRED_AES256_GCM_BY_NULL` key
/// id from `creds-util.h` — unchanged through v261, the systemd a host's
/// closure carries:
///
/// ```text
///   0  16  key id      CRED_AES256_GCM_BY_NULL
///  16   4  key size    le32 32
///  20   4  block size  le32 1 — GCM is a stream mode, and systemd checks it
///  24   4  iv size     le32 12
///  28   4  tag size    le32 16
///  32  12  iv
///  44   4  NUL to the next eight-byte boundary
///          ── the header above is the AEAD's additional data, in full ──
///  48   8  timestamp   le64
///  56   8  not-after   le64
///  64   4  name size   le32
///  68   n  name, then NUL to the next eight-byte boundary
///          the payload
///          the AES-256-GCM tag over all of it
/// ```
///
/// Everything from the timestamp down is ciphertext, and the file itself is
/// base64: `LoadCredentialEncrypted=` reads it with `READ_FULL_FILE_UNBASE64`
/// and refuses what does not decode.
///
/// # Panics
///
/// Panics unless `name` is between 1 and 255 bytes, the width systemd
/// accepts.
pub(super) fn encrypt(name: &str, payload: &[u8]) -> String {
    assert!(
        !name.is_empty() && name.len() <= 255,
        "`{name}` is no credential name; systemd allows 1 to 255 bytes"
    );

    let iv = iv(name, payload);
    let mut header = Vec::new();
    header.extend_from_slice(&NULL);
    for field in [KEY, BLOCK, IV, TAG] {
        header.extend_from_slice(&le32(field));
    }
    header.extend_from_slice(&iv);
    pad(&mut header);

    let mut sealed = Vec::new();
    sealed.extend_from_slice(&ALWAYS.to_le_bytes());
    sealed.extend_from_slice(&ALWAYS.to_le_bytes());
    sealed.extend_from_slice(&le32(name.len()));
    sealed.extend_from_slice(name.as_bytes());
    pad(&mut sealed);
    sealed.extend_from_slice(payload);

    let tag = Aes256Gcm::new_from_slice(&key())
        .expect("aes-256 takes the thirty-two bytes sha-256 gives it")
        .encrypt_in_place_detached(Nonce::from_slice(&iv), &header, &mut sealed)
        .expect("a credential is a megabyte at most, and gcm seals gigabytes");

    let mut bytes = header;
    bytes.append(&mut sealed);
    bytes.extend_from_slice(&tag);
    text(&bytes)
}

/// Returns systemd's null key: `sha256_hash_host_and_tpm2_key` with neither
/// a host key nor a TPM2 key to hash — the SHA-256 of nothing.
fn key() -> [u8; 32] {
    Sha256::new().finalize().into()
}

/// Returns the IV, derived from what it covers rather than drawn at random:
/// an image is named by its bytes, and one host must assemble to one disk.
///
/// Under a key systemd publishes the IV hides nothing; its whole job is to be
/// a function of the credential it covers.
fn iv(name: &str, payload: &[u8]) -> [u8; IV] {
    let mut hash = Sha256::new();
    hash.update(name.as_bytes());
    hash.update(payload);
    hash.finalize()[..IV].try_into().expect("sha-256 is longer")
}

/// Returns a header field: systemd reads every one of them as a
/// little-endian `u32`.
fn le32(field: usize) -> [u8; 4] {
    u32::try_from(field)
        .expect("a header field is a u32")
        .to_le_bytes()
}

/// Pads `bytes` to the next eight-byte boundary, as systemd's headers run.
fn pad(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(8), 0);
}

/// Returns the file's own encoding, as `systemd-creds encrypt` writes it:
/// base64, wrapped, one trailing newline.
fn text(bytes: &[u8]) -> String {
    let base64 = STANDARD.encode(bytes);
    let mut text = String::with_capacity(base64.len() + base64.len() / COLUMNS + 1);
    for line in base64.as_bytes().chunks(COLUMNS) {
        text.push_str(std::str::from_utf8(line).expect("base64 is ascii"));
        text.push('\n');
    }
    text
}

/// Reads a credential file the way systemd does — the name it embeds and the
/// payload under it — checking every header field and the tag on the way.
///
/// The test that what assembly writes is what a boot opens.
#[cfg(test)]
pub(crate) fn decrypt(cred: &str) -> (String, Vec<u8>) {
    use aes_gcm::Tag;

    let bytes = STANDARD
        .decode(cred.replace('\n', ""))
        .expect("a credential file is base64, and systemd reads nothing else");
    let field = |at: usize| {
        usize::try_from(u32::from_le_bytes(
            bytes[at..at + 4].try_into().expect("four bytes"),
        ))
        .expect("a header field")
    };

    assert_eq!(bytes[..16], NULL, "the key id is not systemd's null key");
    assert_eq!(field(16), KEY, "key size");
    assert_eq!(field(20), BLOCK, "block size");
    assert_eq!(field(24), IV, "iv size");
    assert_eq!(field(28), TAG, "tag size");
    let header = (32 + IV).next_multiple_of(8);
    assert_eq!(bytes[32 + IV..header], [0; 4], "the header's padding");

    let (aad, rest) = bytes.split_at(header);
    let (sealed, tag) = rest.split_at(rest.len() - TAG);
    let mut plaintext = sealed.to_vec();
    Aes256Gcm::new_from_slice(&key())
        .expect("a thirty-two byte key")
        .decrypt_in_place_detached(
            Nonce::from_slice(&bytes[32..32 + IV]),
            aad,
            &mut plaintext,
            Tag::from_slice(tag),
        )
        .expect("the tag verifies under systemd's null key");

    let name_size = usize::try_from(u32::from_le_bytes(
        plaintext[16..20].try_into().expect("four bytes"),
    ))
    .expect("a name size");
    let name = String::from_utf8(plaintext[20..20 + name_size].to_vec()).expect("a name is utf-8");
    let metadata = (20 + name_size).next_multiple_of(8);
    assert!(
        plaintext[20 + name_size..metadata]
            .iter()
            .all(|byte| *byte == 0),
        "the metadata header runs to a boundary in NUL bytes"
    );
    (name, plaintext[metadata..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A credential systemd itself encrypted, so the key, the additional data
    /// and every offset below are checked against the implementation that has
    /// to read ours, not against this file's reading of the source:
    ///
    /// ```text
    /// printf 'belmont-payload-0123456789' > plain
    /// systemd-creds encrypt --with-key=null --name=belmont plain -
    /// ```
    ///
    /// under systemd 261. Its IV and timestamps are its own; everything else
    /// is what `encrypt` produces.
    const SYSTEMDS_OWN: &str = concat!(
        "BYRp2vb1QySABUnaD46i+yAAAAABAAAADAAAABAAAADbYghENPB/ioUVnV8AAAAAcpL9CKoh0SuX0OE\n",
        "keT0mcHgNgdptu9ata4Q8n6cUP+Om7RyqOeQ/u4nYk5vyyElX1MB3k+hhJMs+8phCpRR2TkoT0mJltc\n",
        "vpHzQ=\n",
    );

    #[test]
    fn systemds_own_credential_decrypts_under_the_null_key() {
        let (name, payload) = decrypt(SYSTEMDS_OWN);
        assert_eq!(name, "belmont");
        assert_eq!(payload, b"belmont-payload-0123456789");
    }

    /// The key systemd derives when it has neither a host key nor a TPM2 to
    /// hash — the number the whole encrypted credential rests on.
    #[test]
    fn the_null_key_is_the_sha256_of_nothing() {
        assert_eq!(
            hex::encode(key()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    /// The header, field by field, at the offsets systemd's reader indexes:
    /// a credential sits in an ESP for the life of the machine, and the boot
    /// that opens it can be any number of releases later.
    #[test]
    fn the_file_is_the_header_systemd_indexes() {
        let bytes = STANDARD
            .decode(encrypt("belmont", &[0xab; 80]).replace('\n', ""))
            .unwrap();

        assert_eq!(bytes[..16], NULL);
        assert_eq!(bytes[16..20], 32u32.to_le_bytes());
        assert_eq!(bytes[20..24], 1u32.to_le_bytes());
        assert_eq!(bytes[24..28], 12u32.to_le_bytes());
        assert_eq!(bytes[28..32], 16u32.to_le_bytes());
        assert_eq!(bytes[44..48], [0; 4], "the header runs to a boundary");
        // 48 header, 32 metadata (16 of timestamps, 4 of name size, 7 of
        // name, 5 of padding), the payload, the tag.
        assert_eq!(bytes.len(), 48 + 32 + 80 + 16);
    }

    /// The timestamps assembly writes: a credential that is current whenever
    /// the host it belongs to boots.
    #[test]
    fn an_encrypted_credential_never_expires() {
        let cred = encrypt("belmont", b"payload");
        let bytes = STANDARD.decode(cred.replace('\n', "")).unwrap();
        let mut plaintext = bytes[48..bytes.len() - 16].to_vec();
        Aes256Gcm::new_from_slice(&key())
            .unwrap()
            .decrypt_in_place_detached(
                Nonce::from_slice(&bytes[32..44]),
                &bytes[..48],
                &mut plaintext,
                aes_gcm::Tag::from_slice(&bytes[bytes.len() - 16..]),
            )
            .unwrap();
        assert_eq!(plaintext[..8], ALWAYS.to_le_bytes());
        assert_eq!(plaintext[8..16], ALWAYS.to_le_bytes());
    }

    /// The round trip the daemon's first boot makes: the name systemd
    /// validates against the file's stem, and the payload underneath it.
    #[test]
    fn an_encrypted_credential_decrypts_to_what_it_carried() {
        let payload: Vec<u8> = (0..=255u8).collect();
        let (name, opened) = decrypt(&encrypt("belmont", &payload));
        assert_eq!(name, "belmont");
        assert_eq!(opened, payload);

        let (name, opened) = decrypt(&encrypt("other", b""));
        assert_eq!(name, "other");
        assert!(opened.is_empty());
    }

    /// The property a content-addressed image rests on: nothing about the
    /// file varies but the credential it carries.
    #[test]
    fn one_credential_encrypts_to_one_file() {
        assert_eq!(
            encrypt("belmont", b"payload"),
            encrypt("belmont", b"payload")
        );
        assert_ne!(
            encrypt("belmont", b"payload"),
            encrypt("belmont", b"payloae")
        );
        assert_ne!(
            encrypt("belmont", b"payload"),
            encrypt("belmonu", b"payload")
        );
    }

    /// The file is base64 wrapped the way `systemd-creds encrypt` wraps it,
    /// because a credential systemd cannot un-base64 is a credential it
    /// refuses.
    #[test]
    fn a_credential_file_is_wrapped_base64() {
        let cred = encrypt("belmont", &[0xab; 512]);
        assert!(cred.ends_with('\n'));
        let lines: Vec<_> = cred.lines().collect();
        for line in &lines[..lines.len() - 1] {
            assert_eq!(line.len(), COLUMNS);
        }
        assert!(lines.last().unwrap().len() <= COLUMNS);
    }
}
