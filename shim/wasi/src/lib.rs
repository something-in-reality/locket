//! `random_get` of `wasi_snapshot_preview1`, by `wasi:random/random@0.3`.

/// A WASI errno; `random_get` returns none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(u16);

impl Errno {
    pub const fn raw(&self) -> u16 {
        self.0
    }
}

pub type Size = usize;

/// Fills the `length` bytes at `buffer` from `wasi:random/random`.
///
/// # Safety
///
/// `buffer` is valid for writes of `length` bytes.
pub unsafe fn random_get(buffer: *mut u8, length: Size) -> Result<(), Errno> {
    let mut filled = 0;
    while filled < length {
        let bytes = wasip3::random::random::get_random_bytes((length - filled) as u64);
        // SAFETY: the caller grants `length` bytes at `buffer`; at most the rest are written.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.add(filled), bytes.len()) };
        filled += bytes.len();
    }
    Ok(())
}
