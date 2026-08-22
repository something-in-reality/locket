//! The flake reference: what nix evaluates a flake from, and how a revision
//! is held to it.

use std::fmt;

use protocol::Rev;

use crate::error::{Error, Result};

/// The scheme nix reads a git repository under.
const GIT: &str = "git+";

/// The scheme nix reads a directory under, which no revision holds.
const PATH: &str = "path:";

/// The parameter nix holds a git flake to one revision by.
const REV: &str = "rev=";

/// A flake reference: the text nix resolves a flake from.
///
/// nix owns the grammar; this owns the one operation belmont performs on one,
/// which is [`pinned`](FlakeRef::pinned).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FlakeRef(String);

impl FlakeRef {
    /// Returns the reference nix reads the git repository at `url` under.
    #[must_use]
    pub fn git(url: &str) -> Self {
        FlakeRef(format!("{GIT}{url}"))
    }

    /// Returns this reference held to `rev`, replacing whatever revision it
    /// already carries.
    ///
    /// nix reads the first `rev` a reference carries and drops the rest, so a
    /// second would leave the incoming one in force.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] on a path flake: nix accepts `rev` on one and echoes
    /// the claimed revision back having verified it against nothing, so the
    /// pin would name a revision without holding the source to it.
    pub fn pinned(&self, rev: &Rev) -> Result<Self> {
        if self.0.starts_with(PATH) {
            return Err(Error::value(
                "a flake reference a revision holds, which a path flake is not",
                &self.0,
            ));
        }
        let (base, query) = self.0.split_once('?').unwrap_or((&self.0, ""));
        let pin = format!("{REV}{rev}");
        let mut params: Vec<&str> = query
            .split('&')
            .filter(|param| !param.is_empty() && !param.starts_with(REV))
            .collect();
        params.push(&pin);
        Ok(FlakeRef(format!("{base}?{}", params.join("&"))))
    }
}

impl From<String> for FlakeRef {
    fn from(text: String) -> Self {
        FlakeRef(text)
    }
}

impl fmt::Display for FlakeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rev() -> Rev {
        "e4bae1bd10c9c57b2cf517953ab70060a828ee6f"
            .parse()
            .expect("a revision")
    }

    // nix reads the first `rev` a reference carries and drops the rest, so a
    // second would leave the incoming one in force. A reference already
    // carrying a revision has it replaced.
    #[test]
    fn a_pinned_reference_names_one_revision() {
        let rev = rev();
        let stale = "1".repeat(40);
        for source in [
            "github:012-dev/belmont".to_owned(),
            "git+https://example.invalid/belmont?ref=main".to_owned(),
            format!("github:012-dev/belmont?rev={stale}"),
            format!("git+https://example.invalid/belmont?rev={stale}&ref=main"),
        ] {
            let held = FlakeRef::from(source).pinned(&rev).expect("a pin");
            let held = held.to_string();
            assert_eq!(held.matches(REV).count(), 1, "{held}");
            assert!(held.ends_with(&format!("{REV}{rev}")), "{held}");
            assert!(!held.contains(&stale), "{held}");
        }
        assert_eq!(
            FlakeRef::from("git+https://example.invalid/belmont?ref=main".to_owned())
                .pinned(&rev)
                .expect("a pin")
                .to_string(),
            format!("git+https://example.invalid/belmont?ref=main&{REV}{rev}")
        );
    }

    // The url a declaration writes reaches nix as a git flake.
    #[test]
    fn a_git_reference_is_its_url_under_nixs_own_scheme() {
        let remote = FlakeRef::git("https://github.com/012-dev/fixture.git");
        assert_eq!(
            remote.to_string(),
            "git+https://github.com/012-dev/fixture.git"
        );
        assert_eq!(
            remote.pinned(&rev()).expect("a pin").to_string(),
            format!("git+https://github.com/012-dev/fixture.git?{REV}{}", rev())
        );
    }

    // nix echoes a claimed revision back on a path flake without holding the
    // source to it, and a pin that names a revision it does not hold is worse
    // than none.
    #[test]
    fn a_path_flake_refuses_to_be_pinned() {
        let err = FlakeRef::from("path:/nix/store/aaaa-source".to_owned())
            .pinned(&rev())
            .expect_err("a path flake")
            .to_string();
        assert!(err.contains("path flake"), "{err}");
        assert!(err.contains("path:/nix/store/aaaa-source"), "{err}");
    }
}
