//! The one reader of a locket and of the accounts beside it.
//!
//! A locket is `locket.toml`, or `chain/<name>.toml` in a chain of several: the inputs, the
//! roles, and the hosts, each with its `system`, the [`Machine`] that runs it (a platform, a
//! [`Guest`] of a `hypervisor`, or a [`Cloud`] host of a `project` `accounts/google-cloud/`
//! declares), its [`StateVersion`], modules and users. Its identity derives from the root seed and the file. Reading spawns no process: it
//! parses the file, walks the declaration's directory, and seals under the root seed.
//!
//! - [`Locket::open`] derives every id and resolves every [`Host`] of either [`Class`]: its
//!   modules, the [`protocol::process::File`]s it manages, the secrets it may read ([`Readable`]),
//!   each rekeyed for it, its users and its machine. A darwin host builds and activates its
//!   own system.
//! - [`Membership::open`] derives a locket's name and [`Pinned`] identity from its file alone;
//!   [`Membership::read`] reads a machine's from [`MEMBERSHIP`].
//! - [`Secret::write`] seals a plaintext under the root at its source.
//! - [`directory`] reads the declaration's directory as the store holds it.
//! - [`accounts`] reads `accounts/`, which the lockets of a chain share, as TOML tables by
//!   provider and account, and opens each provider's token; [`Requirements`] is what a host
//!   requires of them, and [`public`] holds a locket's gateway to its edge. The names a
//!   requirement states are [`dns`]'s and [`google_cloud`]'s: `provision` reads each provider's
//!   grammar from the tables and acts on the requirements.
//!
//! # Files
//!
//! A locket is a directory:
//!
//! ```text
//! infrastructure/
//! ├── locket.toml                         # the locket, its roles and its hosts
//! ├── locket.lock                         # the pinned inputs
//! ├── modules/
//! │   ├── shell/                          # a module: a folder of parts, nothing else
//! │   │   ├── zsh.nix                     # a part with no data
//! │   │   └── helix/                      # a part with data
//! │   │       ├── default.nix
//! │   │       └── home/.config/helix/config.toml
//! │   └── mail/
//! │       └── stalwart/
//! │           ├── default.nix
//! │           ├── stalwart.toml           # a file its default.nix reads
//! │           └── secrets/resend-key.secret
//! ├── users/alice/                        # a user: one part
//! │   ├── default.nix
//! │   ├── home/.gitconfig
//! │   └── secrets/netrc.secret
//! ├── apps/
//! │   └── website.nix                     # an app: its source and domain
//! └── accounts/
//!     └── github/
//!         ├── token.secret                # the provider's sealed token
//!         └── acme.toml                   # an account at a provider
//! ```
//!
//! `locket.toml` states the locket, the roles and the hosts, and nothing else. Everything else is
//! an entry of a folder beside it, one file or folder per thing, which a host or an account names.
//! Any other shape under `modules/`, `users/`, `apps/` or `accounts/` is refused, naming the path.
//! A name with no entry is refused, naming the file to write; [`Locket::unnamed`] lists each entry
//! nothing names, which `diff` notes.
//!
//! A chain is several lockets under one key: `locket new chain` moves `locket.toml` to
//! `chain/<name>.toml`, and the lockets share `modules/`, `users/`, `apps/` and `accounts/`.
//!
//! # The locket's file
//!
//! ```toml
//! [locket]
//! name          = "home"
//! nixpkgs       = "github:NixOS/nixpkgs/nixos-unstable"
//! nix-darwin    = "github:nix-darwin/nix-darwin"
//! state-version = { nixos = "26.11", darwin = 6 }
//! modules       = ["zones"]   # what the locket holds beside its hosts
//!
//! [roles]
//! store   = ["dev"]       # the object store; the first holds the log
//! builder = ["dev"]       # NixOS hosts, in order
//!
//! [hosts.laptop]
//! system  = "aarch64-darwin"
//! modules = ["shell"]
//! users   = ["alice"]
//!
//! [hosts.dev]
//! system  = { hypervisor = "laptop", memory = "8GiB", disk = "64GiB" }
//! modules = ["shell"]
//! users   = ["alice"]
//! apps    = ["website"]
//! ```
//!
//! `[locket]` states the inputs and the `state-version` of each class of host the locket has, the
//! release its first hosts of the class were installed with; `deploy` names the one to state where
//! it is missing. Its `modules` are the modules whose parts' `locket` module states what the
//! locket holds beside its hosts, such as a DNS record that uses no host's name; none when absent. Every role is a list of hosts, and [`Role::definition`] states what each does
//! and requires. A host lists all its modules, users and apps: `users` are the accounts on the
//! host, and none means no accounts; `apps` are the apps the host runs, and none means no apps.
//!
//! A host's `system` is its platform, or the table of where it runs: on a Mac as a guest
//! (`hypervisor`, `memory`, `disk`, optional `shares` and `nested-virtualization`), or in a Google
//! Cloud project (`project`, `zone`, `machine-type`, `disk`), which
//! `accounts/google-cloud/<project>.toml` declares.
//!
//! # Modules and users
//!
//! A module, `modules/<module>/`, is a folder of parts and holds nothing else. A part is
//! `<part>.nix`, or `<part>/default.nix` beside its data: `home/`, plain files placed in each
//! user's home; `secrets/<name>.secret`; and any file its `default.nix` reads. A user's folder is
//! one part, whose `home/` goes to that user alone. Each part is
//! `{ inputs?; nixos?; darwin?; locket?; }`: flake inputs, ordinary NixOS and nix-darwin modules,
//! and, in a module `[locket] modules` lists, a module of what the locket holds beside its hosts:
//!
//! ```nix
//! # modules/shell/zsh.nix
//! {
//!   nixos.programs.zsh.enable = true;
//!   darwin.programs.zsh.enable = true;
//! }
//! ```
//!
//! # Apps
//!
//! An app, `apps/<app>.nix`, states the flake reference of its repository and, optionally, the one
//! domain it is served at, which a zone of `accounts/cloudflare/` holds. The file is read with
//! rnix, and any other shape is refused. The source is the generated flake's input `app-<app>`,
//! pinned in the lock and moved by `locket update`; locket never creates or changes an app's
//! repository:
//!
//! ```nix
//! # apps/website.nix
//! {
//!   source = "github:acme/website";
//!   domain = "www.example.com";
//! }
//! ```
//!
//! # Secrets
//!
//! A secret is derived wherever locket can choose its value, and sealed only where someone else
//! issues it. `locket seal <PATH>` seals a value under the key into a `.secret` file in the locket
//! ([`Secret::write`]). A host reads a secret only where its configuration names it, and only its
//! listed modules' and users' own ([`Readable`]):
//!
//! ```nix
//! {
//!   nixos = {
//!     # A service's: a listed module's sealed file, or derived from the host's seed and the name.
//!     systemd.services.mail.secrets = {
//!       resend-key = "sealed";       # /run/locket/resend-key, as the credential %d/resend-key
//!       admin-password = "derived";  # 64 hex digits, the same each time the host is created
//!       dkim = "ed25519";            # a PKCS#8 PEM key the host derives
//!     };
//!     # Each user's: their own users/<user>/secrets/<name>.secret, else a listed module's.
//!     locket.secrets = {
//!       git-token = true;                    # /run/locket/<user>/git-token
//!       docker.path = ".docker/config.json"; # also linked there in the home
//!     };
//!   };
//! }
//! ```
//!
//! A host has one kind per name:
//!
//! | Kind | Value | File |
//! |---|---|---|
//! | `"sealed"` | The own `<part>/secrets/<name>.secret` of exactly one listed module, unique across the module's parts | Yes |
//! | `"derived"` | `Seed<Host>::derived_secret(name)`: a BLAKE3 label, 64 hex digits | None |
//! | `"ed25519"` | `Seed<Host>::ed25519_key(name)`, PKCS#8 v1 PEM (RFC 8410). A `locket.dns` record with `dkim = "<name>"` publishes its public key (RFC 8463) | None |
//!
//! `locket.secrets.<name>` gives each user the host lists their own
//! `users/<user>/secrets/<name>.secret`, else a listed module's, and nothing without either. A
//! sealed secret reaches only the hosts that name it:
//!
//! 1. [`Locket::open`] rekeys every candidate for each host ([`Readable`]), with associated data
//!    `[source, placement]`.
//! 2. The class's secrets module keeps the named ones in `locket.process.secrets`, each service
//!    secret once by name as `protocol::process::Secret`; no other reaches the closure.
//! 3. The opener refuses a secret whose placement is not where it writes it.
//!
//! | Secret | Placed at, on NixOS | Readable by |
//! |---|---|---|
//! | A service's | `/run/locket/<name>` | root; loaded as the unit's credential, and the unit restarts when a sealed one changes |
//! | A user's | `/run/locket/<user>/<name>`, linked at `path` in the home | The user alone |
//!
//! On NixOS the oneshot `locket-secrets.service` alone opens them, on a ramfs behind
//! `/run/locket`. A Mac's process opens them at its start, in its state directory. `diff` notes
//! missing and unread files.
//!
//! # Examples
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use declaration::Locket;
//!
//! let root = Seed::<Root>::read("root.seed")?;
//! let declaration = Locket::open("infrastructure/locket.toml", &root)?;
//! # Ok::<(), declaration::Error>(())
//! ```

mod accounts;
mod app;
pub mod dns;
mod error;
mod file;
pub mod google_cloud;
mod host;
mod locket;
mod manifest;
mod membership;
mod requirements;
mod role;
mod secret;
mod tree;
mod unnamed;

pub use accounts::{
    ACCOUNTS, Accounts, CLOUDFLARE, GOOGLE_CLOUD, account, accounts, public, unknown_project,
};
pub use app::{APPS, App, AppName};
pub use error::{Error, Result};
pub use host::{Class, Cloud, Declared, Guest, Host, Machine, StateVersion};
pub use locket::Locket;
pub use manifest::{CHAIN, LOCKET, chained, hosts, lock, lockets};
pub use membership::{MEMBERSHIP, Membership, Pinned};
pub use requirements::Requirements;
pub use role::{Definition, Role};
pub use secret::{Readable, SECRETS, Secret, unseal};
pub use tree::directory;
