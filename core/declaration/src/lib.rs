//! The one reader of a locket's files: the locket's file, the tree beside it, and its secrets.
//!
//! A locket is `locket.toml`, or `chain/<name>.toml` in a chain of several. [`Locket::open`]
//! reads it under the key and resolves every [`Host`]: the parts it takes, the files it manages
//! in its users' homes ([`File`]), and each secret it may read ([`Readable`]), rekeyed under its
//! seed ([`RekeyedSecret`]). Reading spawns no process: it parses the file, walks the directory
//! and seals under the key.
//!
//! - [`Membership::open`] derives a locket's name and [`Pinned`] identity from its file alone;
//!   [`Membership::read`] reads a machine's from [`MEMBERSHIP`].
//! - [`Secret::write`] seals a plaintext under the key at its source.
//! - [`Accounts`] hands `accounts/` over whole to the module that holds the locket's accounts,
//!   and opens a sealed file there.
//! - [`directory`] reads a directory as nix's store models it.
//!
//! # Files
//!
//! ```text
//! infrastructure/
//! ├── locket.toml                         # the locket, its store hosts and its hosts
//! ├── locket.lock                         # the generated flake's lock
//! ├── modules/
//! │   ├── shell/                          # a module: a folder of parts, nothing else
//! │   │   ├── zsh.nix                     # a part with no data
//! │   │   └── helix/                      # a part with data
//! │   │       ├── default.nix
//! │   │       └── home/.config/helix/config.toml
//! │   └── mail/
//! │       └── stalwart/
//! │           ├── default.nix
//! │           └── secrets/resend-key.secret
//! ├── users/alice/                        # a user: one part
//! │   ├── default.nix
//! │   ├── home/.gitconfig
//! │   └── secrets/netrc.secret
//! └── accounts/                           # the accounts module's, read by it alone
//! ```
//!
//! `modules/`, `users/` and `accounts/` are shared by a chain's lockets. Any other shape under
//! `modules/` or `users/` is refused, naming the path; a name with no entry is refused, naming
//! the directory to make; [`Locket::unnamed`] lists each entry nothing names.
//!
//! # The locket's file
//!
//! ```toml
//! [locket]
//! name          = "home"
//! nixpkgs       = "github:NixOS/nixpkgs/nixos-unstable"
//! nix-darwin    = "github:nix-darwin/nix-darwin"
//! relay         = "https://relay.example.org"
//! state-version = { nixos = "26.11", darwin = 6 }
//! modules       = ["zones"]
//! bucket        = { google-cloud = { project = "acme" } }
//!
//! [roles]
//! store = ["edge", "laptop"]     # the log and the blob store; the first holds the log
//!
//! [hosts.laptop]
//! system  = "aarch64-darwin"     # a machine that exists
//! modules = ["shell"]
//! users   = ["alice"]
//!
//! [hosts.edge]
//! system  = "aarch64-linux"
//! machine = { google-cloud = { zone = "us-central1-a", machine-type = "c4a-standard-1" } }
//! modules = ["shell", "web"]
//! ```
//!
//! A host's `system` is its platform. Its `machine`, and the locket's `bucket`, is one table under
//! a kind ([`provider::Table`]): the kind names the driver or provider registered for it, whose
//! grammar the table is, and this crate reads no further. `[locket] modules` are the modules
//! whose parts' `locket` module states what the locket requires beside its hosts. Every other
//! role than `store` is a NixOS option of the host that holds it.
//!
//! # Parts
//!
//! A part is `<part>.nix`, or `<part>/default.nix` beside its `home/`, plain files placed in each
//! user's home, its `secrets/<name>.secret`, and any file its `default.nix` reads. A user's
//! folder is one part, whose `home/` goes to that user alone. Each is
//! `{ inputs?; nixos?; darwin?; locket?; }`.
//!
//! # Secrets
//!
//! A host reads a secret only where its configuration names it, and only its listed modules' and
//! users' own ([`Readable`]): [`Locket::open`] rekeys each candidate for each host, with
//! associated data `[source, placement]`, and `build`'s modules keep the named ones in its
//! closure.
//!
//! # Examples
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use declaration::Locket;
//!
//! let root = Seed::<Root>::read("root.seed")?;
//! let locket = Locket::open("infrastructure/locket.toml", &root)?;
//! # Ok::<(), declaration::Error>(())
//! ```

mod accounts;
mod error;
mod file;
mod host;
mod locket;
mod manifest;
mod membership;
mod secret;
mod tree;
mod unnamed;

pub use accounts::{ACCOUNTS, Accounts};
pub use error::{Error, Result};
pub use file::{File, RelativePath};
pub use host::{Class, Host, StateVersion};
pub use locket::Locket;
pub use manifest::{CHAIN, LOCKET, chained, lock, lockets};
pub use membership::{MEMBERSHIP, Membership, Pinned};
pub use secret::{Readable, RekeyedSecret, SECRETS, Secret, SecretName, unseal};
pub use tree::directory;
