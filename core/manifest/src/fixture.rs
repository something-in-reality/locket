//! The fixture locket of `nix/checks/fixture` as a deploy reads it. The tests of each module
//! check their rules against it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use identity::{Root, Seed};
use schema::declaration::{Declaration, Platform, World};
use schema::interface::http::HANDLER as HTTP_HANDLER;
use schema::{Hostname, Name};

use crate::*;

/// The output of nix for the fixture locket.
pub(crate) const PRINTED: &str = include_str!("../../../nix/checks/fixture/locket.json");

/// The sealed files the fixture's hosts read, each in the directory of its owner or of a part of
/// its host. The fixture's modules and users declare them, but its directory contains none. Each holds
/// its own path.
pub(crate) const SEALED: [&str; 4] = [
    "modules/base/host/secrets/sync-key.secret",
    "modules/mail/server/secrets/backup-key.secret",
    "modules/mail/server/secrets/resend-key.secret",
    "users/alice/secrets/token.secret",
];

/// The fixture locket's name, from its `locket.nix`.
pub(crate) const FIXTURE: Name = Name::from_static("fixture");

/// The hostname of the relay that [`Fixture::new`] configures for the fixture, which issues its
/// tokens.
pub(crate) const RELAY: &str = "relay.example.org";

/// The fixture's host for the database and the edge.
pub(crate) const EXETER: Name = Name::from_static("exeter");

/// The fixture's builder.
pub(crate) const ARM: Name = Name::from_static("arm");

/// The fixture's Mac.
pub(crate) const MAC: Name = Name::from_static("mac");

/// The app that [`Fixture::new`] places on exeter, as the canonical locket places `site`.
pub(crate) const SITE: Name = Name::from_static("site");

/// The hostname [`SITE`] serves.
pub(crate) const HOSTNAME: Hostname = Hostname::from_static("example.org");

/// The components of the release, each the directory of its crate.
pub(crate) const CLOUDFLARE: Name = Name::from_static("cloudflare");
pub(crate) const GOOGLE_CLOUD: Name = Name::from_static("google-cloud");
pub(crate) const HYPERVISOR: Name = Name::from_static("hypervisor");

/// The fixture locket as a deploy reads it.
pub(crate) struct Fixture {
    /// The output of nix for the fixture.
    pub(crate) printed: Printed,
    /// The fixture's files.
    pub(crate) files: Files,
    /// The settings of each component of the release.
    pub(crate) release: BTreeMap<Name, Definition>,
    /// The fixture's app as nix builds it.
    pub(crate) apps: BTreeMap<Name, Flake>,
    /// The root key of the simulation of seed 0.
    pub(crate) root: Seed<Root>,
}

impl Fixture {
    /// Returns the fixture as nix prints it, with [`SEALED`], the relay [`RELAY`] served on
    /// exeter, its edge, as `relay.nix` serves it, the app [`SITE`] on exeter, and locket's own
    /// release.
    pub(crate) fn new() -> Fixture {
        let mut printed: Printed = serde_json::from_str(PRINTED).expect("what nix prints");
        let key = schema::test::root(0).files_key();
        let sealed = SEALED.map(|path| (path.to_owned(), key.seal(path, path.as_bytes())));
        let sealed = BTreeMap::from(sealed);
        let mut files = Files::new(printed.locket.clone(), sealed).expect("its files");
        files.locket.relay = Some(Hostname::from_static(RELAY));
        let relaying = schema::test::RELAYING;
        let exeter = printed.hosts.get_mut(&EXETER);
        let exeter = exeter.expect("an evaluated host");
        let served = BTreeMap::from([(443, relaying)]);
        exeter.serve.insert(Hostname::from_static(RELAY), served);
        let app = App {
            host: EXETER,
            hostnames: vec![HOSTNAME],
        };
        files.locket.apps.insert(SITE, app);
        let world = World {
            imports: Vec::new(),
            exports: vec![HTTP_HANDLER],
        };
        let flake = Flake {
            built: schema::test::built("site", Platform::Aarch64Linux),
            definition: Definition {
                world,
                component: Component::without_file(),
            },
        };
        Fixture {
            printed,
            files,
            release: RELEASE.clone(),
            apps: BTreeMap::from([(SITE, flake)]),
            root: schema::test::root(0),
        }
    }

    /// Returns the fixture locket.
    pub(crate) fn locket(&mut self) -> &mut Locket {
        &mut self.files.locket
    }

    /// Returns `host` as the fixture's file declares it.
    pub(crate) fn host(&mut self, host: &Name) -> &mut Host {
        self.locket()
            .hosts
            .get_mut(host)
            .expect("a host of the fixture")
    }

    /// Returns `host` as nix evaluates it.
    pub(crate) fn evaluation(&mut self, host: &Name) -> &mut Evaluation {
        let host = self.printed.hosts.get_mut(host);
        host.expect("an evaluated host")
    }

    /// Returns the manifest of the fixture locket.
    pub(crate) fn manifest(&self) -> Manifest<'_> {
        Manifest::new(&self.files, &self.release, &self.printed, &self.apps)
    }

    /// Returns the declaration computed from the fixture.
    pub(crate) fn declare(&self) -> Result<Declared, Error> {
        self.manifest().declare(Some(&self.root), None)
    }

    /// Returns the declaration computed from the fixture.
    pub(crate) fn declaration(&self) -> Declaration {
        let declared = self.declare().expect("the fixture's declaration");
        declared.declaration
    }

    /// Returns the seed of the fixture's host `host`.
    pub(crate) fn seed(&self, host: &Name) -> Seed<identity::Host> {
        self.root.child(&FIXTURE).child(host)
    }
}

/// Returns the machine that the hypervisor of `host` runs as a guest.
pub(crate) fn guest(host: Name) -> Machine {
    Machine {
        vendor: HYPERVISOR,
        at: At::Host(host),
        settings: serde_json::Map::new(),
    }
}

/// Returns the machine that Google Cloud makes in the project `acme`.
pub(crate) fn cloud() -> Machine {
    Machine {
        vendor: GOOGLE_CLOUD,
        at: At::Account("acme".to_owned()),
        settings: serde_json::Map::new(),
    }
}

/// The definition of each component of locket's release, read once for every test.
static RELEASE: LazyLock<BTreeMap<Name, Definition>> = LazyLock::new(release);

/// Returns the definition of each crate of a tool that has a `component.toml`.
fn release() -> BTreeMap<Name, Definition> {
    let entries = |directory: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(directory).expect("the release's components");
        let entries = entries.map(|entry| entry.expect("a component's directory").path());
        entries.collect()
    };
    let crate_of = |path: &PathBuf| path.join(Component::FILE).is_file();
    let top = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let areas = ["components", "infrastructure", "system"].map(|folder| entries(&top.join(folder)));
    let directories = areas.into_iter().flatten().flat_map(|path| {
        if crate_of(&path) {
            vec![path]
        } else {
            entries(&path).into_iter().filter(crate_of).collect()
        }
    });
    (directories)
        .map(|directory| {
            let name = directory.file_name().and_then(|name| name.to_str());
            let name = name.expect("a name").parse().expect("a component's name");
            let definition = Definition::read(&directory).expect("a component's definition");
            (name, definition)
        })
        .collect()
}
