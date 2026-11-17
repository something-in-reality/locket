//! home: a user's home directory, kept in step across the user's hosts through one iroh-docs
//! document.
//!
//! Every host holds real files and edits them locally. A path below the home is one key, its
//! bytes then a NUL byte. Each host writes, as its own author, the hash of the version it holds
//! for a path: its own edit, or its acknowledgement of a version it applied. A version is a
//! regular file's content hash, size and permission bits, a symbolic link's target, or a removal,
//! with the file's modification time and a version vector over the authors; the content is its
//! own blob in the host's store. For one path, a host publishes what its disk holds when that
//! differs from its version, then applies the version no other dominates, and acknowledges it.
//! File events, remote entries, the start and a periodic full pass all take that one path.
//!
//! # What syncs
//!
//! A host publishes the files its walk includes: `.belmontignore` in every directory, in
//! gitignore syntax, then every `.gitignore`, with hidden files and `.git` included. Without a
//! `.belmontignore` at the home's root, the walk includes nothing. The paths a [`Config`]
//! excludes never sync. A home that syncs only `code`, and the ignore file itself:
//!
//! ```text
//! /*
//! !/.belmontignore
//! !/code
//! ```
//!
//! # Conflicts
//!
//! Two concurrent versions of a path resolve the same way on every host: a present file over a
//! removal, then the later modification time. The host whose version lost, with other content,
//! renames its file to `<name>.conflict-<host>` beside the path (then `-2`, `-3`, ... when that
//! exists), which syncs as a file of its own.
//!
//! # The host process
//!
//! [`ProtectCallbackHandler::new`] comes first: its callback goes to the blob store's collector.
//! [`Server::builder`] then spawns the docs engine on the store, the router mounts
//! [`Server::docs`], and [`Server::run`] runs every home.
//!
//! # Sync
//!
//! A host syncs each document with each of its peers by iroh-docs' set reconciliation: at the
//! start, after every entry the host writes, and with each full pass. It serves a peer's sync of
//! a document only when the peer is one of that document's peers.

mod error;
mod server;
mod sync;
mod version;

pub use error::{Error, Result};
/// The ALPN the home documents sync on: iroh-docs' own protocol.
pub use iroh_docs::ALPN as DOCS_ALPN;
pub use server::{Builder, Config, ProtectCallbackHandler, Server};
