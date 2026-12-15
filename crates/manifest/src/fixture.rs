//! The fixture locket of `nix/checks/fixture` as a deploy reads it. The tests of each module
//! check their rules against it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use identity::{Root, Seed};
use schema::declaration::{Declaration, Platform, World};
use schema::interface::HTTP_HANDLER;
use schema::{Hostname, Name};
use wit_parser::{Resolve, WorldItem, WorldKey};

use crate::*;

/// The output of nix for the fixture locket.
pub(crate) const PRINTED: &str = include_str!("../../../nix/checks/fixture/locket.json");

/// The sealed files the fixture's hosts read, each in the directory of its owner or of a part of
/// its host. The fixture's modules and users declare them, but its directory contains none.
pub(crate) const SEALED: [&str; 4] = [
    "modules/base/host/secrets/sync-key.secret",
    "modules/mail/server/secrets/backup-key.secret",
    "modules/mail/server/secrets/resend-key.secret",
    "users/alice/secrets/token.secret",
];

/// The accounts: Cloudflare's zone `example.org`, and Google Cloud's `acme`, which contains
/// exeter's bucket `backup` as the fixture's module `mail` configures it.
pub(crate) const ACCOUNTS: [(&str, &str); 2] = [
    ("accounts/cloudflare/example.org.toml", ""),
    ("accounts/google-cloud/acme.toml", ""),
];

/// The fixture locket's name, from its `locket.nix`.
pub(crate) const FIXTURE: Name = Name::from_static("fixture");

/// The hostname of the relay that the starter configures for the fixture, which issues its
/// tokens.
pub(crate) const RELAY: &str = "relay.example.org";

/// The fixture's host for the database and the edge.
pub(crate) const EXETER: Name = Name::from_static("exeter");

/// The fixture's builder.
pub(crate) const ARM: Name = Name::from_static("arm");

/// The fixture's Mac.
pub(crate) const MAC: Name = Name::from_static("mac");

/// The app the starter places on exeter, as the canonical locket places `site`.
pub(crate) const SITE: Name = Name::from_static("site");

/// The hostname [`SITE`] serves.
pub(crate) const HOSTNAME: Hostname = Hostname::from_static("example.org");

/// The components of the release, each a directory of `components/`.
pub(crate) const SECRETS: Name = Name::from_static("secrets");
pub(crate) const NIXOS: Name = Name::from_static("nixos");
pub(crate) const EDGE: Name = Name::from_static("edge");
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
    /// The fixture's hosts and app as nix evaluates them.
    pub(crate) evaluated: Evaluated,
    /// The root key of the simulation of seed 0.
    pub(crate) root: Seed<Root>,
}

impl Fixture {
    /// Returns the fixture as nix prints it, with [`SEALED`] and [`ACCOUNTS`], the relay
    /// [`RELAY`], the app [`SITE`] on exeter, and the release of `components/`.
    pub(crate) fn new() -> Fixture {
        let printed: Printed = serde_json::from_str(PRINTED).expect("what nix prints");
        let lockets = printed.lockets.clone();
        let mut files = Files::new(lockets, ACCOUNTS, SEALED).expect("its files");
        let locket = files.lockets.get_mut(&FIXTURE).expect("the fixture");
        locket.relay = Some(Hostname::from_static(RELAY));
        let app = App {
            hosts: vec![EXETER],
            hostnames: vec![HOSTNAME],
        };
        locket.apps.insert(SITE, app);
        let mut evaluated = Evaluated {
            hosts: printed.hosts.clone(),
            apps: BTreeMap::new(),
        };
        let flake = Flake {
            built: schema::test::built("site", Platform::Aarch64Linux),
            world: World {
                imports: Vec::new(),
                exports: vec![HTTP_HANDLER.to_owned()],
            },
            component: None,
        };
        evaluated.apps.insert(SITE, flake);
        Fixture {
            printed,
            files,
            release: release(),
            evaluated,
            root: schema::test::root(0),
        }
    }

    /// Returns the fixture locket.
    pub(crate) fn locket(&mut self) -> &mut Locket {
        self.files.lockets.get_mut(&FIXTURE).expect("the fixture")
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
        let hosts = self.evaluated.hosts.get_mut(&FIXTURE);
        hosts
            .and_then(|hosts| hosts.get_mut(host))
            .expect("an evaluated host")
    }

    /// Returns the manifest of the fixture locket.
    pub(crate) fn manifest(&self) -> Manifest<'_> {
        let locket = &self.files.lockets[&FIXTURE];
        Manifest::new(&self.files, locket, &self.release, &self.evaluated)
    }

    /// Returns the declaration computed from the fixture.
    pub(crate) fn declare(&self) -> Result<Declared, Error> {
        self.manifest().declare(&self.root, &BTreeMap::new())
    }

    /// Returns the declaration computed from the fixture, with no bucket's access.
    pub(crate) fn declaration(&self) -> Declaration {
        let declared = self.declare().expect("the fixture's declaration");
        (declared.declaration(&self.root, &[])).expect("the declaration")
    }

    /// Returns the seed of the fixture's host `host`.
    pub(crate) fn seed(&self, host: &Name) -> Seed<identity::Host> {
        self.root.child(&FIXTURE).child(host)
    }
}

/// Returns the settings of each component in `components/`, alone or in the directory of its
/// area: its `component.toml` and its world.
fn release() -> BTreeMap<Name, Definition> {
    let entries = |directory: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(directory).expect("the release's components");
        let entries = entries.map(|entry| entry.expect("a component's directory").path());
        entries.collect()
    };
    let crate_of = |path: &PathBuf| path.join(Component::FILE).is_file();
    let areas = entries(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../components"));
    let directories = areas.into_iter().flat_map(|path| {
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
            let file = std::fs::read_to_string(directory.join(Component::FILE));
            let component = file
                .expect("its file")
                .parse()
                .expect("its `component.toml`");
            let world = world(&directory);
            (name, Definition { world, component })
        })
        .collect()
}

/// Returns the world declared by the `world.wit` in `directory`, resolved as the command's
/// `release::world` resolves it: each imported interface that has a function, and each export.
fn world(directory: &Path) -> World {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(directory).expect("the world resolves");
    let world = resolve.select_world(&[package], None).expect("one world");
    let world = &resolve.worlds[world];
    let imported = |item: &WorldItem| {
        matches!(item, WorldItem::Interface { id, .. }
            if !resolve.interfaces[*id].functions.is_empty())
    };
    let exported = |item: &WorldItem| matches!(item, WorldItem::Interface { .. });
    let named = |key: &WorldKey| resolve.name_world_key(key);
    World {
        imports: (world.imports.iter())
            .filter(|(_, item)| imported(item))
            .map(|(key, _)| named(key))
            .collect(),
        exports: (world.exports.iter())
            .filter(|(_, item)| exported(item))
            .map(|(key, _)| named(key))
            .collect(),
    }
}
