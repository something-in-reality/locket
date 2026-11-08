//! [`FileSystemObject`]: a file, a symbolic link or a directory, as nix's store models one, and its
//! serialisation as a NAR.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;

/// The string a NAR opens with.
const MAGIC: &str = "nix-archive-1";

/// A file system object as nix's store models one: a regular file with its executable bit and
/// contents, a symbolic link with its target, or a directory of named objects.
///
/// [`Tree::add`](crate::Tree::add) adds one to the store as its NAR, nix's archive format, which
/// writes each directory's entries in the order of their names' bytes.
///
/// # Examples
///
/// ```
/// use std::collections::BTreeMap;
///
/// use nix::FileSystemObject;
///
/// let tree = FileSystemObject::Directory(BTreeMap::from([
///     ("README".into(), FileSystemObject::Regular { executable: false, contents: b"hello\n".to_vec() }),
///     ("link".into(), FileSystemObject::Symlink { target: "README".into() }),
/// ]));
/// assert!(matches!(tree, FileSystemObject::Directory(entries) if entries.len() == 2));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileSystemObject {
    /// A regular file.
    Regular {
        /// Whether the file is executable.
        executable: bool,
        /// The file's bytes.
        contents: Vec<u8>,
    },
    /// A symbolic link.
    Symlink {
        /// Where the link points.
        target: PathBuf,
    },
    /// A directory, each entry by its name.
    Directory(BTreeMap<OsString, FileSystemObject>),
}

impl FileSystemObject {
    /// Returns the object's NAR: the archive nix hashes and adds it from.
    pub(crate) fn to_nar(&self) -> Vec<u8> {
        let mut nar = Vec::new();
        string(&mut nar, MAGIC);
        self.write(&mut nar);
        nar
    }

    /// Appends the object to `nar`.
    fn write(&self, nar: &mut Vec<u8>) {
        string(nar, "(");
        match self {
            FileSystemObject::Regular {
                executable,
                contents,
            } => {
                string(nar, "type");
                string(nar, "regular");
                if *executable {
                    string(nar, "executable");
                    string(nar, "");
                }
                string(nar, "contents");
                string(nar, contents);
            }
            FileSystemObject::Symlink { target } => {
                string(nar, "type");
                string(nar, "symlink");
                string(nar, "target");
                string(nar, target.as_os_str().as_bytes());
            }
            FileSystemObject::Directory(entries) => {
                string(nar, "type");
                string(nar, "directory");
                for (name, entry) in entries {
                    string(nar, "entry");
                    string(nar, "(");
                    string(nar, "name");
                    string(nar, name.as_bytes());
                    string(nar, "node");
                    entry.write(nar);
                    string(nar, ")");
                }
            }
        }
        string(nar, ")");
    }
}

/// Appends a NAR string: its length, its bytes, and zeroes to the next multiple of eight.
fn string(nar: &mut Vec<u8>, bytes: impl AsRef<[u8]>) {
    let bytes = bytes.as_ref();
    nar.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    nar.extend_from_slice(bytes);
    nar.resize(nar.len().next_multiple_of(8), 0);
}

#[cfg(test)]
mod tests {
    use sha2::{Digest as _, Sha256};

    use super::*;
    use crate::NarHash;

    // The NAR of a file, as `nix hash path` of a file holding `hello\n` hashes it.
    #[test]
    fn regular_file_hashes_as_nix_hashes_it() {
        let file = FileSystemObject::Regular {
            executable: false,
            contents: b"hello\n".to_vec(),
        };
        let hash = NarHash::from(<[u8; 32]>::from(Sha256::digest(file.to_nar())));
        assert_eq!(
            hash.to_string(),
            "sha256-HDfQGvQL4ugGkd48w99EN3ppmvuxfGjwgJZLL9Bx/BM="
        );
    }
}
