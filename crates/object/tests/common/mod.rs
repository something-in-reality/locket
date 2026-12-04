//! What the store's and the bucket's tests share.

use std::path::PathBuf;

use tempfile::TempDir;

/// Returns `size` bytes of the keyed BLAKE3 output stream of `seed`.
pub(crate) fn generate(seed: u8, size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    blake3::Hasher::new_keyed(&[seed; 32])
        .finalize_xof()
        .fill(&mut bytes);
    bytes
}

/// Returns a new directory and its canonical path.
pub(crate) fn directory() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a directory");
    let root = dir.path().canonicalize().expect("the directory's path");
    (dir, root)
}
