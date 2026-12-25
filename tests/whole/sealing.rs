//! How the command seals in a simulation: each value for the same readers once, and to one length in every process.
//!
//! age draws from the operating system alone and takes no seed. Its last stanza is of a random length, and the length
//! of a message decides which of two hosts of a simulation is first. The bytes differ from process to process.

use std::collections::{BTreeMap, BTreeSet};
use std::iter::{once, repeat_with};
use std::sync::{LazyLock, Mutex};

use schema::Path;
use seal::{Error, Recipients, Sealed};

/// The recipients, the readers and the value of a file.
type Content = (Vec<String>, BTreeSet<Path>, Vec<u8>);

static SEALED: LazyLock<Mutex<BTreeMap<Content, Sealed>>> = LazyLock::new(Mutex::default);

/// The likeliest length of age's random stanza, which one in 133 has.
const LENGTH: usize = 56;

/// Returns the length of the last stanza of `file`.
fn last(file: &[u8]) -> Option<usize> {
    let end = file.windows(5).position(|at| at == b"\n--- ")?;
    let start = file[..end].windows(4).rposition(|at| at == b"\n-> ")?;
    Some(end - start)
}

/// Returns `value` as it was sealed to `readers` before, or else as `recipients` seal it once its length is
/// [`LENGTH`].
pub(crate) fn seal(
    recipients: &Recipients,
    value: &[u8],
    readers: &BTreeSet<Path>,
) -> Result<Sealed, Error> {
    let keys = once(&recipients.locket).chain(recipients.hosts.values());
    let keys = keys.map(ToString::to_string).collect();
    let content = (keys, readers.clone(), value.to_vec());
    let mut known = SEALED.lock().expect("not poisoned");
    if let Some(sealed) = known.get(&content) {
        return Ok(sealed.clone());
    }
    let fits = |sealed: &Result<Sealed, Error>| match sealed {
        Ok(sealed) => last(sealed.as_bytes()) == Some(LENGTH),
        Err(_) => true,
    };
    let sealed = repeat_with(|| recipients.seal(value, readers)).find(fits);
    let sealed = sealed.expect("without end")?;
    known.insert(content, sealed.clone());
    Ok(sealed)
}
