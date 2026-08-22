//! The length-prefixed field the grammar's hashes are composed from.

/// Absorbs one length-prefixed field of a hash.
///
/// The length prefix keeps no pair of inputs hashing alike by running one
/// field into the next. The one spelling every hash in the crate is composed
/// from.
pub(crate) fn field(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}
