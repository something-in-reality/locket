//! What a process has sealed, so that it seals each value for the same readers once, and to the same length in every
//! process.
//!
//! age draws from the operating system alone and takes no seed. Its last stanza is of a random length, and the length
//! of a message decides which of two hosts of a simulation is first. The bytes differ from process to process.

use std::collections::BTreeMap;
use std::iter::repeat_with;
use std::sync::{LazyLock, Mutex};

use crate::{Named, Path};

#[cfg(not(debug_assertions))]
compile_error!("`test-utils` of `seal` keeps what it seals in memory, so no release has it");

/// The recipients, the readers and the value of a file.
type Content = (Vec<String>, Vec<Path>, Vec<u8>);

static SEALED: LazyLock<Mutex<BTreeMap<Content, Vec<u8>>>> = LazyLock::new(Mutex::default);

/// The likeliest length of age's random stanza, which one in 133 has.
const LENGTH: usize = 56;

/// Returns the length of the last stanza of `file`.
fn last(file: &[u8]) -> Option<usize> {
    let end = file.windows(5).position(|at| at == b"\n--- ")?;
    let start = file[..end].windows(4).rposition(|at| at == b"\n-> ")?;
    Some(end - start)
}

/// Returns `value` as it was sealed to `named` before, or else as `seal` returns it once its length is [`LENGTH`].
pub(crate) fn sealed(named: &Named<'_>, value: &[u8], seal: impl Fn() -> Vec<u8>) -> Vec<u8> {
    let recipients = named.recipients.iter().map(ToString::to_string).collect();
    let readers = named.readers.iter().cloned().collect();
    let mut sealed = SEALED.lock().expect("not poisoned");
    let sealed = sealed.entry((recipients, readers, value.to_vec()));
    let fits = |file: &Vec<u8>| last(file) == Some(LENGTH);
    let seal = || repeat_with(seal).find(fits).expect("without end");
    sealed.or_insert_with(seal).clone()
}
