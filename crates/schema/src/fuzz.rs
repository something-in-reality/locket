//! The parser of a store's registrations, as the fuzz target `narinfo` runs it. Only cargo-fuzz
//! sets `cfg(fuzzing)`.

use crate::ParseError;
use crate::nix::narinfo::NarInfo;

/// Parses the store's registration of each path, as [`NarInfo::registrations`] parses what
/// `nix-store --dump-db` prints.
///
/// # Errors
///
/// Returns [`ParseError`] for text of any other form.
pub fn registered(text: &str) -> Result<Vec<NarInfo>, ParseError> {
    NarInfo::registered(text)
}
