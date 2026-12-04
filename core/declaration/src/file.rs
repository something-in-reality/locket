//! [`File`], a file a host manages in a home, from its imports' `home/` trees.

use std::collections::BTreeMap;
use std::fmt;

use identity::{Name, UserName};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::host::Declared;
use crate::tree::Imports;

/// A file a host manages in its owner's home, linked to the store copy of its source.
///
/// `Display` writes `~<owner>/<path>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    /// The user that owns the file.
    pub owner: UserName,
    /// The path below the owner's home.
    pub path: RelativePath,
    /// The declaration-relative path of its source, whose store copy it links to.
    pub source: String,
}

impl fmt::Display for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "~{}/{}", self.owner, self.path)
    }
}

/// A relative path of normal components, none empty, `.` or `..`, so it stays below any
/// directory it is joined to.
///
/// # Examples
///
/// ```
/// use declaration::RelativePath;
///
/// let path = RelativePath::try_from(".config/token".to_owned())?;
/// assert_eq!(path.as_str(), ".config/token");
/// assert!(RelativePath::try_from("../etc/shadow".to_owned()).is_err());
/// # Ok::<(), declaration::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelativePath(String);

impl RelativePath {
    /// Returns the path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RelativePath {
    type Error = Error;

    /// Parses a relative path.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not such a path.
    fn try_from(text: String) -> Result<Self> {
        let plain = |component: &str| !matches!(component, "" | "." | "..");
        if text.split('/').all(plain) {
            Ok(RelativePath(text))
        } else {
            Err(Error::value(
                "a relative path, without `.` or `..` components",
                text,
            ))
        }
    }
}

impl From<RelativePath> for String {
    fn from(path: RelativePath) -> Self {
        path.0
    }
}

impl fmt::Display for RelativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// Returns every file `declared` manages on `host`, from its imports, in import order.
///
/// A `home/` file lands at its path below the home of each user that carries it, owned by that
/// user; each user's path has one source.
///
/// # Errors
///
/// [`Error::SourceTwice`] if two sources claim one user's path, and [`Error::Value`] if a path is
/// not relative of normal components.
pub(crate) fn files(host: &Name, declared: &Declared, imports: &Imports) -> Result<Vec<File>> {
    let mut files = Vec::new();
    let mut sources = BTreeMap::new();
    for import in declared.imports() {
        let users = import.users(&declared.users);
        for managed in &imports[import].files {
            let source = managed.source.as_str();
            let path = RelativePath::try_from(managed.path.clone())?;
            for user in users {
                if let Some(other) = sources.insert((user, path.clone()), source) {
                    return Err(Error::SourceTwice {
                        path: format!("~{user}/{path}"),
                        host: host.clone(),
                        first: other.to_owned(),
                        second: source.to_owned(),
                    });
                }
                files.push(File {
                    owner: user.clone(),
                    path: path.clone(),
                    source: managed.source.clone(),
                });
            }
        }
    }
    Ok(files)
}
