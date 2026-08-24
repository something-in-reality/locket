//! The build input: one host's composition and where the cluster's services
//! are, which is the whole of what nix reads of the declaration and the whole
//! of what its digest hashes. Every derivation the lock leaves to composition
//! happens here: a `~` expanded for the users that carry it, ownership and
//! ancestors from tree position, the blob and mode of each sealed placement,
//! the home each user persists, and the services this host holds. compose
//! renders and walks nothing.

use std::collections::{BTreeMap, BTreeSet};

use identity::Name;
use serde::Serialize;

use crate::error::{Error, Result};
use crate::hash::field;
use crate::host::{Host, ROOT, Selects, UserName};
use crate::selection::{Destination, Placement};
use crate::{Location, Lock, Nixpkgs, Root, RootName, Selection, Service, Topology};
use protocol::{Hash, Rev};

/// The mode an ancestor directory is created with.
///
/// One a placement makes under a user's home is that user's alone, one on the
/// way to an absolute path is the system's.
const OWNED: &str = "0700";
const SYSTEM: &str = "0755";

/// The mode a sealed file's plaintext lands at: its owner's, and nobody
/// else's.
///
/// A placed file is a link into the store and takes the store's mode; a sealed
/// one is written by the daemon, so this is the whole of what decides it.
const SEALED: &str = "0600";

/// The group a user's files belong to: NixOS' own for ordinary users.
const USERS: &str = "users";

/// The derivation context of a host's build input.
///
/// A digest moves when what the host builds from moves, and never otherwise.
const DIGEST: &str = "belmont lock v1 digest";

/// What one host builds from: the whole of the declaration nix evaluates.
///
/// [`Lock::digest`] hashes this rendering and the composition's argument
/// document nests it verbatim, so every field here decides that host's build
/// identity and a field added here reaches nix hashed with nothing else to
/// write.
#[derive(Debug, Serialize)]
pub struct Input<'a> {
    /// The host's composition.
    pub spec: Spec<'a>,
    /// Where the cluster's services are: the endpoints this host dials, which
    /// the composition renders into the host's own configuration.
    pub topology: Topology,
}

/// One host's composition.
#[derive(Debug, Serialize)]
pub struct Spec<'a> {
    /// The host this composition is for.
    pub host: &'a Name,
    /// The nix system the host builds for.
    pub system: &'a str,
    /// Where the host exists.
    pub location: &'a Location,
    /// The `fetchTree` node the lock's pin is: the one nixpkgs there is,
    /// resolved.
    ///
    /// `fetchTree` verifies the hash against what it fetches.
    pub nixpkgs: Fetch<'a>,
    /// The `.nix` fragments nix imports, tree-relative.
    pub modules: Vec<&'a str>,
    /// `pkgs.<name>` for each, named once however many selections declare it.
    pub packages: BTreeSet<&'a str>,
    /// The files the host places, resolved onto it.
    pub files: Vec<File<'a>>,
    /// What survives a reboot by virtue of a user existing: their home.
    pub persist: Vec<String>,
    /// The services this host runs.
    pub services: Services<'a>,
}

/// The `fetchTree` node nix resolves the pin through.
///
/// One spelling of the node: a host's spec and the generic system's arguments
/// carry the same one, so both fetch one nixpkgs.
#[derive(Debug, Serialize)]
pub struct Fetch<'a> {
    /// The fetcher `fetchTree` dispatches on.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// The repository's owner.
    pub owner: &'static str,
    /// The repository's name.
    pub repo: &'static str,
    /// The revision the pin resolved to.
    pub rev: &'a Rev,
    /// The NAR hash `fetchTree` holds the fetched tree to.
    #[serde(rename = "narHash")]
    pub nar_hash: &'a str,
}

/// One placed file, resolved: the bytes, the destination, the owner of both,
/// and the ancestors created on the way.
///
/// A plain placement links into the store. A sealed one carries its blob and
/// its mode, and the composition writes those beside the store path of the
/// ciphertext, which is what the switch opens.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct File<'a> {
    /// The file's path in the data repo, which is also the associated data its
    /// envelope authenticates.
    pub src: &'a str,
    /// Where the file lands on the host: [`Placement::destination`] with its
    /// `~` expanded, absolute.
    pub path: String,
    /// The owner of the destination.
    pub owner: &'a str,
    /// The group the destination belongs to.
    pub group: &'static str,
    /// The ancestors created on the way to the destination.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<Directory>,
    /// The sealed half, for a `.secret` and nothing else.
    ///
    /// Flattened, so a sealed placement is one record with two more keys
    /// rather than a nested object the composition and the daemon would each
    /// have to reach through.
    #[serde(flatten)]
    pub sealed: Option<Sealed>,
}

/// A placement's sealed half: the blob its ciphertext is committed under, and
/// the mode its plaintext lands at.
///
/// The blob is the address `Cluster::secret_path` names, so it rides the
/// digest: a rotation re-seals, the address moves, and every host that carries
/// the file builds a new closure.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Sealed {
    /// The rewrapped blob's content address.
    pub blob: Hash,
    /// The mode the opened plaintext lands at.
    pub mode: &'static str,
}

/// A directory a placement creates on the way to its destination.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Directory {
    /// The directory's absolute path.
    pub path: String,
    /// The mode it is created with.
    pub mode: &'static str,
}

/// The services this host runs. Placement selects, so each module composes
/// unconditionally.
#[derive(Debug, Serialize)]
pub struct Services<'a> {
    /// Whether this host runs the log.
    pub log: bool,
    /// The object store, where this host runs one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object: Option<Object>,
    /// The builder, where this host runs one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builder: Option<Builder<'a>>,
}

/// The object store as this host runs it.
#[derive(Debug, Serialize)]
pub struct Object {
    /// The days an unrooted object is kept before collection.
    #[serde(rename = "grace-days")]
    pub grace_days: u32,
}

/// The builder as this host runs it.
#[derive(Debug, Serialize)]
pub struct Builder<'a> {
    /// nix `--max-jobs`: concurrent derivations.
    pub jobs: u32,
    /// nix `--cores`: cores per derivation; 0 gives each job the machine.
    pub cores: u32,
    /// Where the builder fetches the revisions it publishes as `Head`.
    pub repo: &'a str,
    /// Every system the cluster names; the module subtracts the host's own to
    /// derive what it emulates.
    pub systems: BTreeSet<&'a str>,
}

impl<'a> From<&'a Nixpkgs> for Fetch<'a> {
    /// Returns the pin as the node `fetchTree` resolves it through, which
    /// verifies the hash against what it fetches.
    fn from(pin: &'a Nixpkgs) -> Self {
        Fetch {
            kind: "github",
            owner: "nixos",
            repo: "nixpkgs",
            rev: &pin.rev,
            nar_hash: &pin.hash,
        }
    }
}

impl Lock {
    /// Returns the composition `host` builds from.
    ///
    /// Every host the lock names has one, and a host it does not name is a
    /// refusal.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the lock names no such host, or walked none of
    /// a selection it names.
    pub fn spec<'a>(&'a self, host: &'a Name) -> Result<Spec<'a>> {
        let declared = self.declared(host)?;
        let services = self.services();
        let holds = |service| {
            services
                .hosts(service)
                .is_some_and(|hosts| hosts.contains(host))
        };

        let mut modules = Vec::new();
        let mut packages = BTreeSet::new();
        for selected in declared.selected() {
            let selection = self.selection(host, selected.root, selected.name)?;
            modules.extend(selection.modules.iter().map(String::as_str));
            packages.extend(selection.packages.iter().map(String::as_str));
        }

        Ok(Spec {
            host,
            system: &declared.system,
            location: &declared.location,
            nixpkgs: self.nixpkgs().into(),
            modules,
            packages,
            files: self.placed(host, declared)?,
            persist: declared.users.iter().map(home).collect(),
            services: Services {
                log: holds(Service::Log),
                object: services
                    .object
                    .as_ref()
                    .filter(|_| holds(Service::Object))
                    .map(|object| Object {
                        grace_days: object.grace_days,
                    }),
                builder: services
                    .builder
                    .as_ref()
                    .filter(|_| holds(Service::Builder))
                    .map(|builder| Builder {
                        jobs: builder.jobs,
                        cores: builder.cores,
                        repo: self.repo(),
                        systems: self.hosts().values().map(|h| h.system.as_str()).collect(),
                    }),
            },
        })
    }

    /// Returns the build input `host` composes from: its spec, and where the
    /// cluster's services are.
    ///
    /// # Errors
    ///
    /// Whatever [`Lock::spec`] refuses with.
    pub fn input<'a>(&'a self, host: &'a Name) -> Result<Input<'a>> {
        Ok(Input {
            spec: self.spec(host)?,
            topology: self.to_topology(),
        })
    }

    /// Returns [`Lock::input`] rendered: the one rendering of a host's build
    /// input there is.
    ///
    /// These are the bytes the composition's argument document nests and nix
    /// evaluates, so a change to the rendering moves [`Lock::digest`], which is
    /// correct: it changes what nix evaluates.
    ///
    /// # Errors
    ///
    /// [`Error::Json`] when the input does not render, and whatever
    /// [`Lock::spec`] refuses with.
    pub fn render_input(&self, host: &Name) -> Result<String> {
        Ok(serde_json::to_string(&self.input(host)?)?)
    }

    /// Returns the digest of what `host` composes from.
    ///
    /// The belmont revision that evaluates it, the build input nix evaluates,
    /// then the content hash of every selection the host names, in placement
    /// order.
    ///
    /// The pin carries the evaluator, the input carries everything nix reads
    /// of the declaration, the hashes carry the bytes below them, so two
    /// revisions whose digests agree for a host build that host identically.
    /// The builder compares digests and walks no trees. One resolution the
    /// lock records is a deliberate non-input: an identity card, because a
    /// card is dialled and never enters the closure. A sealed blob's address
    /// is an input, because the composition reads the ciphertext at it.
    ///
    /// The argument document nix reads carries [`Input`] and, beside it, the
    /// roots this builder found belmont, the data repo and the committed blobs
    /// at. Those roots are excluded here: the revision below holds belmont's
    /// own content, the selection hashes hold the data repo's and a blob's
    /// address holds its own, so two builders with different checkouts derive
    /// one digest for one host.
    ///
    /// # Errors
    ///
    /// Whatever [`Lock::render_input`] refuses with.
    pub fn digest(&self, host: &Name) -> Result<Hash> {
        let declared = self.declared(host)?;
        let mut hasher = blake3::Hasher::new_derive_key(DIGEST);
        field(&mut hasher, self.belmont().rev.to_string().as_bytes());
        field(&mut hasher, self.render_input(host)?.as_bytes());
        for selected in declared.selected() {
            let selection = self.selection(host, selected.root, selected.name)?;
            field(&mut hasher, selection.hash.as_bytes());
        }
        Ok(Hash::from(*hasher.finalize().as_bytes()))
    }

    /// Returns the host the lock states, or the refusal that names it.
    fn declared(&self, host: &Name) -> Result<&Host> {
        self.hosts()
            .get(host)
            .ok_or_else(|| Error::declared(format!("the lock declares no host `{host}`")))
    }

    /// Returns the files a host places, resolved onto it.
    ///
    /// A `~` expanded for every user that carries it, ownership and ancestors
    /// from tree position, and one source per destination.
    ///
    /// The lock holds every host to this as it validates, so a lock that cannot
    /// compose never parses.
    pub(crate) fn placed<'a>(&'a self, host: &Name, declared: &'a Host) -> Result<Vec<File<'a>>> {
        let mut files = Vec::new();
        for selected in declared.selected() {
            let selection = self.selection(host, selected.root, selected.name)?;
            for placed in &selection.files {
                let sealed = placed
                    .secret
                    .then(|| self.sealed(host, &placed.src))
                    .transpose()?;
                files.extend(place(placed, selected.carriers, sealed));
            }
        }

        let mut taken = BTreeMap::new();
        for file in &files {
            if let Some(other) = taken.insert(file.path.as_str(), file.src) {
                return Err(Error::declared(format!(
                    "host `{host}`: expected one source for `{}`, found {other} and {}",
                    file.path, file.src
                )));
            }
        }
        Ok(files)
    }

    /// Returns the sealed half of `src` as `host` carries it: the blob the
    /// rewrap committed for this host, and the mode its plaintext lands at.
    ///
    /// The one join between a placement and the lock's `[[secrets]]`. A lock
    /// whose seals cover their audiences answers for every sealed placement
    /// it holds, and validation checks that first, so what survives here is a
    /// document naming no `[[secrets]]` block for a file the tree seals.
    fn sealed(&self, host: &Name, src: &str) -> Result<Sealed> {
        let secret = self
            .secrets()
            .iter()
            .find(|secret| secret.src == src)
            .ok_or_else(|| Error::declared(format!("the lock seals no `{src}`")))?;
        let blob = *secret
            .sealed
            .get(host)
            .ok_or_else(|| Error::declared(format!("`{src}` is not sealed for `{host}`")))?;
        Ok(Sealed { blob, mode: SEALED })
    }

    /// Returns one of a host's selections, as the walk found it.
    fn selection(&self, host: &Name, root: Root, name: &RootName) -> Result<&Selection> {
        self.selections(root).get(name.as_str()).ok_or_else(|| {
            Error::declared(format!(
                "host `{host}` selects `{name}` and the lock walked no such {root}"
            ))
        })
    }
}

/// Returns a user's home: the one place the path is spelled.
fn home(user: &UserName) -> String {
    format!("/home/{user}")
}

/// Resolves one placement onto the host: a home destination for each carrier,
/// an absolute one once.
///
/// Ownership follows the tree: a home file belongs to its user and a root file
/// to root. One blob reaches every carrier, each under its own owner, which is
/// what a `home/` `.secret` under a shared leaf is.
fn place<'a>(
    placed: &'a Placement,
    carriers: &'a [UserName],
    sealed: Option<Sealed>,
) -> Vec<File<'a>> {
    match &placed.destination {
        Destination::Home(sub) => carriers
            .iter()
            .map(|user| {
                let base = home(user);
                File {
                    src: &placed.src,
                    path: format!("{base}/{sub}"),
                    owner: user.as_str(),
                    group: USERS,
                    dirs: ancestors(sub)
                        .map(|dir| Directory {
                            path: format!("{base}/{dir}"),
                            mode: OWNED,
                        })
                        .collect(),
                    sealed,
                }
            })
            .collect(),
        Destination::Absolute(sub) => vec![File {
            src: &placed.src,
            path: format!("/{sub}"),
            owner: ROOT,
            group: ROOT,
            dirs: ancestors(sub)
                // The top-level directory (/etc, /var, …) pre-exists.
                .skip(1)
                .map(|dir| Directory {
                    path: format!("/{dir}"),
                    mode: SYSTEM,
                })
                .collect(),
            sealed,
        }],
    }
}

/// Returns the proper ancestors of a relative path, shallowest first.
fn ancestors(rel: &str) -> impl Iterator<Item = &str> {
    rel.match_indices('/').map(|(at, _)| &rel[..at])
}
