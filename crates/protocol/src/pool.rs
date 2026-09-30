//! The pool's contents, by name: the agreement between the nix that builds a
//! genesis pool and the daemon that converges from it (`belmont-nixos`).
//! [`Pool::declared`] is the one declaration, `protocol/pool.json` is what it
//! renders, and `build/nix/generic.nix` reads that document, so drift is a
//! failing test rather than a machine that never switches.
//!
//! A genesis pool carries three things beyond the layout's directories: the
//! closure's store paths under `nix/store`, the registration that makes them
//! valid to nix, and a symlink naming the toplevel to switch into. A pool
//! that converges from the log carries none of them, and the daemon decides
//! which kind it is standing on by looking for the symlink.

use serde::Serialize;

/// What a pool carries, by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Pool {
    /// Where the layout's `pool` partition is mounted: the root the names
    /// below are relative to.
    pub mount: &'static str,
    /// `nix-store --load-db` material for the shipped closure, at the pool
    /// root.
    ///
    /// The spelling is `make-ext4-fs.nix`'s own, kept rather than coined.
    pub registration: &'static str,
    /// The genesis pointer: a symlink at the pool root naming the shipped
    /// closure's toplevel.
    ///
    /// Present exactly when the pool carries a closure.
    pub toplevel: &'static str,
}

impl Pool {
    /// Returns the declared contract.
    ///
    /// # Examples
    ///
    /// ```
    /// use protocol::Pool;
    ///
    /// assert_eq!(Pool::declared().mount, "/pool");
    /// ```
    #[must_use]
    pub const fn declared() -> Self {
        Pool {
            mount: "/pool",
            registration: "nix-path-registration",
            toplevel: "genesis",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `pool.json` is what nix reads, this type is what the daemon reads, and
    // the committed document is what the type renders. A field added or
    // renamed fails here until the document is re-rendered.
    #[test]
    fn committed_document_is_what_the_type_renders() {
        assert_eq!(
            include_str!("../pool.json"),
            serde_json::to_string_pretty(&Pool::declared()).expect("rendering the pool") + "\n"
        );
    }
}
