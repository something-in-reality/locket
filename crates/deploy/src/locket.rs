//! The locket in one process: `deploy`'s steps against the hosts of a [`Locket`], each running
//! [`daemon::test_utils::serve`], so the parts compose as they do on machines: the log, the blob
//! stores, the builder, converge and the switch. It runs on Linux and macOS alike.
//!
//! Hosts `a` (the log, an object store and the builder), `b` (no role) and `m` (darwin, so it
//! builds its own system, as a Mac does). A NixOS host starts on the image
//! [`build::boots_own_image`] gives it, `a` on its own system and `b` on the base system, which
//! names no host ([`Composed::base`]); `m` starts on the base system too, as a Mac's first
//! `deploy` switches it. `deploy` runs on the test's runtime with a store of its own, evaluating
//! through [`Evaluation`], which writes each host's system as what it was composed of
//! ([`composed`]), so a change to the declaration changes the system, and a host listing the
//! module `unbuildable` fails to build.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::time::Duration;

use build::{Requirements, SecretRequirements};
use daemon::test_utils::{
    Composed, Locket, Node, WAIT, Warnings, eventually, failed, loopback, settle,
};
use log::Record;
use nix::test_utils::Store;
use protocol::process::SecretName;
use protocol::{Counts, Stage};

use super::*;
use crate::reach::Reach;

/// The locket's name.
const CLUSTER: &str = "test";

/// The hosts, each with its platform.
const HOSTS: [(&str, &str); 3] = [
    ("a", "x86_64-linux"),
    ("b", "x86_64-linux"),
    ("m", "aarch64-darwin"),
];

/// The plaintext of the secret every host reads.
const TOKEN: &str = "a token";

/// The secret every host's user reads, the own secret of the module `base` every host lists,
/// held by its one part.
const TOKEN_SECRET: &str = "modules/base/base/secrets/token.secret";

/// The secret the user of a host listing the module `reader`, as `b` does, reads, that module's
/// own.
const GREETING: &str = "modules/reader/reader/secrets/greeting.secret";

/// Returns what `host` of `declaration` is composed of: its process holds the secrets its users
/// read, as `lib.compose` keeps those `locket.secrets` names ([`named`]) of the ones each user
/// may read: `token` on every host and `greeting` on a host that lists the module `reader`.
fn composed(declaration: &declaration::Locket, host: &declaration::Host) -> Composed {
    let mut process = build::process(declaration, host);
    let users = host.secrets().users.iter().map(|(user, secrets)| {
        let mut secrets = secrets.clone();
        secrets.retain(|name, _| named().contains(name));
        (user.clone(), secrets)
    });
    process.secrets.users = users.collect();
    Composed {
        host: host.name().to_string(),
        modules: host.modules().to_vec(),
        process,
    }
}

/// Returns the names `locket.secrets` gives every host's users.
fn named() -> BTreeSet<SecretName> {
    ["token", "greeting"]
        .map(|name| name.parse().expect("a secret's name"))
        .into()
}

/// The locket's evaluation as `deploy` runs it: each host's system, instantiated into the
/// store of the process that evaluates.
struct Evaluation<'a> {
    declaration: &'a declaration::Locket,
    store: &'a Store,
}

impl Evaluate for Evaluation<'_> {
    async fn system(&self, host: &declaration::Host) -> build::Result<Derivation<System>> {
        Ok(composed(self.declaration, host).derivation(self.store))
    }

    async fn requirements(&self, host: &declaration::Host) -> build::Result<Requirements> {
        Ok(Requirements {
            secrets: SecretRequirements {
                opened: composed(self.declaration, host).process.secrets,
                named: named(),
            },
            accounts: declaration::Requirements::default(),
        })
    }

    async fn records(&self) -> build::Result<declaration::dns::Records> {
        Ok(declaration::dns::Records::new())
    }
}

/// How a `deploy` ended: each host's change as planned, and its exit code.
#[derive(Debug)]
struct Deployed {
    changes: BTreeMap<String, Change>,
    code: ExitCode,
}

impl Deployed {
    /// Returns the hosts planned as `change`.
    fn planned(&self, change: Change) -> BTreeSet<&str> {
        let changes = self.changes.iter();
        let planned = changes.filter(|(_, planned)| **planned == change);
        planned.map(|(host, _)| host.as_str()).collect()
    }
}

/// The locket's hosts with what `deploy` reads: the declaration in the locket's directory, the
/// store `deploy` evaluates into, the log's host, the modules each host lists beside `base`, and
/// the user every host carries.
struct Fixture {
    locket: Locket,
    store: Store,
    log: String,
    modules: BTreeMap<String, Vec<String>>,
    user: String,
}

impl Fixture {
    /// Writes the declaration, starts the machines, `a` on its own system as `locket build image
    /// a` writes it and `b` and `m` on the base system, and starts each process.
    async fn new(warnings: &Warnings) -> Fixture {
        let hosts = HOSTS.map(|(host, _)| host);
        let locket = Locket::new(CLUSTER, &hosts, warnings).await;
        let user = uzers::get_current_username().expect("this process's user");
        let user = user.to_string_lossy().into_owned();
        let declared = locket.dir().join("declaration");
        for module in ["base", "reader", "extra", "broken", "unbuildable"] {
            let part = declared.join("modules").join(module).join(module);
            fs_err::create_dir_all(&part).expect("a module");
            fs_err::write(part.join("default.nix"), "{ nixos = { }; darwin = { }; }\n")
                .expect("a module");
        }
        let users = declared.join("users").join(&user);
        fs_err::create_dir_all(&users).expect("a user");
        fs_err::write(
            users.join("default.nix"),
            "{ nixos = { }; darwin = { }; }\n",
        )
        .expect("a user");
        let mut modules: BTreeMap<String, Vec<String>> =
            hosts.map(|host| (host.to_owned(), Vec::new())).into();
        modules.insert("b".to_owned(), vec!["reader".to_owned()]);
        let fixture = Fixture {
            store: Store::serve(&locket.dir().join("nix.sock")),
            locket,
            log: "a".to_owned(),
            modules,
            user,
        };
        fixture.seal(TOKEN_SECRET, TOKEN);
        fixture.seal(GREETING, "first");
        fixture.write();
        let declaration = fixture.declaration();
        for host in declaration.hosts() {
            let node = &fixture.locket.hosts[host.name().as_str()];
            let system =
                if host.class() == Class::Nixos && build::boots_own_image(&declaration, host) {
                    let derivation = composed(&declaration, host).derivation(&node.store);
                    let mut daemon = Daemon::connect(node.store.socket())
                        .await
                        .expect("its store");
                    let image = node.dir.join("image");
                    derivation
                        .build(&mut daemon, &image, |_| {})
                        .await
                        .expect("its own system")
                } else {
                    Composed::base(&node.store)
                };
            fixture.locket.boot(host.name().as_str(), &system);
        }
        fixture.locket.start().await;
        fixture
    }

    /// Returns the declaration's directory.
    fn declared(&self) -> PathBuf {
        self.locket.dir().join("declaration")
    }

    /// Seals `plaintext` as the secret `path` of the declaration.
    fn seal(&self, path: &str, plaintext: &str) {
        let secret: Secret = path.parse().expect("a secret");
        let sealed = secret.write(&self.locket.root(), &self.declared(), plaintext.as_bytes());
        sealed.expect("the secret sealed");
    }

    /// Writes the locket's file: `a` and `b` hold the store, the log's host named first so it
    /// holds the log, `a` builds, and every host carries the user and lists `base` and its
    /// modules.
    fn write(&self) {
        let other = if self.log == "a" { "b" } else { "a" };
        let mut file = format!(
            "[locket]\n\
             nixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
             nix-darwin = \"github:nix-darwin/nix-darwin\"\n\
             state-version = {{ nixos = \"26.11\", darwin = 6 }}\n\n\
             [roles]\nstore = [\"{}\", \"{other}\"]\nbuilder = [\"a\"]\n",
            self.log
        );
        for (host, system) in HOSTS {
            let modules =
                std::iter::once("base").chain(self.modules[host].iter().map(String::as_str));
            let modules: Vec<String> = modules.map(|module| format!("\"{module}\"")).collect();
            file.push_str(&format!(
                "\n[hosts.{host}]\nsystem = \"{system}\"\nmodules = [{}]\nusers = [\"{}\"]\n",
                modules.join(", "),
                self.user,
            ));
        }
        let chain = self.declared().join("chain");
        fs_err::create_dir_all(&chain).expect("the chain");
        fs_err::write(chain.join(format!("{CLUSTER}.toml")), file).expect("the locket");
    }

    /// Declares `modules` for `host`, beside `base`, and writes the locket's file.
    fn declare(&mut self, host: &str, modules: &[&str]) {
        let modules = modules.iter().map(|module| (*module).to_owned()).collect();
        self.modules.insert(host.to_owned(), modules);
        self.write();
    }

    /// Opens the declaration.
    fn declaration(&self) -> declaration::Locket {
        let path = self
            .declared()
            .join("chain")
            .join(format!("{CLUSTER}.toml"));
        declaration::Locket::open(&path, &self.locket.root()).expect("the declaration")
    }

    /// Plans the declaration as `diff` does, over no account, and runs `act` on the machines'
    /// plan, or the refusal, with what acting on it takes and where it prints.
    async fn planned<T>(
        &self,
        act: impl AsyncFnOnce(Result<(Plan, Machines<'_>)>, &Live) -> T,
    ) -> T {
        let declaration = self.declaration();
        let root = self.locket.root();
        let endpoint = loopback(&self.locket.lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let reach = Reach::declared(&declaration, &root, endpoint)
            .await
            .expect("the locket's reach");
        self.locket
            .lookup
            .set_endpoint_info(reach.endpoint().addr());
        let acted = reach.close_after(async {
            let mut daemon = Daemon::connect(self.store.socket())
                .await
                .expect("the store");
            let credentials = Credentials::held(&declaration, &root);
            let evaluation = Evaluation {
                declaration: &declaration,
                store: &self.store,
            };
            let live = Live::new(&Layout::default());
            let opened = Opened {
                declaration: &declaration,
                infrastructure: &self.declared(),
                root: &root,
                reach: &reach,
                credentials: &credentials,
                daemon: &mut daemon,
                mac: None,
                disks: None,
            };
            let run = observe(opened, &evaluation, &live).await;
            let planned = run.machines.map(|machines| machines.expect("a locket"));
            act(planned, &live).await
        });
        let acted = acted.await;
        // `close_after` bounds the close by `DRAIN`; the test waits for it, so the endpoint
        // drops closed however long a loaded machine takes.
        reach.endpoint().close().await;
        acted
    }

    /// Runs `deploy` on the declaration, its follow ended by `interrupt`; returns each host's
    /// change and the exit code.
    async fn deploy_until(&self, interrupt: impl Future<Output = std::io::Result<()>>) -> Deployed {
        self.planned(async |planned, live| {
            let (plan, machines) = planned.expect("the plan");
            let changes = changes(&plan);
            let published = machines
                .publish(plan, &BTreeSet::new(), live, interrupt)
                .await;
            let (code, _) = published.expect("the publish");
            Deployed { changes, code }
        })
        .await
    }

    /// Runs `deploy` to its end.
    async fn deploy(&self) -> Deployed {
        self.deploy_until(std::future::pending()).await
    }

    /// Waits until every host runs the system the newest `Declaration` names for it, and opens
    /// the secret every host reads.
    async fn converged(&self) {
        self.locket.converged().await;
        eventually("each host to open its secret", || {
            let hosts = self.locket.hosts.values();
            hosts
                .into_iter()
                .all(|host| host.opened("token").as_deref() == Some(TOKEN))
        })
        .await;
    }
}

/// Returns each host's change as `plan` plans it, by name.
fn changes(plan: &Plan) -> BTreeMap<String, Change> {
    let newest = plan.against.newest().map(|newest| &newest.payload);
    let changes = plan.record.plan(newest).into_iter();
    changes
        .map(|(host, _, change, _)| (host.to_string(), change))
        .collect()
}

/// Runs `scenario` on a fixture.
async fn scenario<F: Future<Output = ()>>(scenario: impl FnOnce(Fixture) -> F) {
    daemon::test_utils::scenario(async |warnings| scenario(Fixture::new(&warnings).await).await)
        .await;
}

/// Requires every change of `deployed` to be [`Change::Unchanged`].
fn unchanged(deployed: &Deployed) {
    let changes = deployed.changes.values();
    assert!(
        changes
            .into_iter()
            .all(|change| *change == Change::Unchanged),
        "{deployed:?}"
    );
}

// Against an empty log every host plans new. `a`, the bootstrap host, which holds the log and
// builds its own system, boots its own image; `b` boots the base system, the same whichever host
// boots it, and runs before any `Declaration` names it. `deploy` appends one `Declaration`, waits
// for a store host to hold every closure, and exits 0, leaving `m`, a Mac whose process has yet
// to report. Each host converges: `a` keeps the system it booted and builds `b`'s, which `b`
// installs from `a`'s blob store, building nothing; `m` installs its derivation and builds its
// own. Each host's `Status` names the system it runs, `b` opens the secret of its module, and the
// log holds a `Deploy` of each host `a` builds. `b`'s progress goes through the build, with its
// derivation built, and the fetch, and `m`'s through its own build and no fetch, each author's in
// stage order; none is outstanding once the hosts run their systems. A second plan is
// unchanged for every host.
#[tokio::test]
async fn converge() {
    scenario(async |fixture| {
        let locket = &fixture.locket;
        let (a, b, m) = (&locket.hosts["a"], &locket.hosts["b"], &locket.hosts["m"]);
        assert_eq!(a.composed().host, "a", "a's own system");
        assert_eq!(b.running(), Composed::base(&b.store));
        assert_eq!(b.running(), Composed::base(&a.store), "one base system");
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        assert_eq!(
            deployed.planned(Change::New),
            BTreeSet::from(["a", "b", "m"])
        );
        fixture.converged().await;
        let declared = [
            locket.declared("a").await,
            locket.declared("b").await,
            locket.declared("m").await,
        ];
        let built = |node: &Node| -> Vec<System> {
            node.store
                .built()
                .into_iter()
                .map(nix::test_utils::system)
                .collect()
        };
        assert_eq!(built(a), declared[..2], "a's own image, then b's");
        assert_eq!(built(b), []);
        assert_eq!(built(m), declared[2..]);
        assert!(b.store.added().contains(declared[1].store_path()));
        assert!(!m.store.added().contains(declared[2].store_path()));
        for (node, system) in [a, b, m].into_iter().zip(&declared) {
            assert_eq!(node.running(), *system);
        }
        for (host, system) in ["a", "b", "m"].into_iter().zip(&declared) {
            let statuses = locket.statuses(host).await;
            assert!(
                statuses.iter().any(|status| status.system == *system),
                "{host}"
            );
        }
        assert_eq!(b.opened("greeting").as_deref(), Some("first"));
        let deploys = locket.records::<protocol::Deploy>().await;
        let deployed: BTreeSet<Id<Host>> =
            deploys.iter().map(|deploy| deploy.payload.host).collect();
        assert_eq!(deployed, BTreeSet::from([a.id, b.id]));
        // Each author's stages in the log's order, which holds them in order, then every stage.
        let stages = |progress: &[Record<protocol::Progress>]| -> BTreeSet<Stage> {
            let authors: BTreeSet<_> = progress.iter().map(|record| record.author).collect();
            for author in authors {
                let authored = progress.iter().filter(|record| record.author == author);
                let stages: Vec<Stage> = authored.map(|record| record.payload.stage).collect();
                assert!(stages.is_sorted(), "{progress:?}");
            }
            progress.iter().map(|record| record.payload.stage).collect()
        };
        let at = |stage| move |record: &Record<protocol::Progress>| record.payload.stage == stage;
        let fetched = |progress: &[Record<protocol::Progress>]| {
            let counted = |record: &Record<protocol::Progress>| {
                at(Stage::Build)(record) && record.payload.counts == Some(Counts::derivations(1, 1))
            };
            progress.iter().any(counted) && progress.iter().any(at(Stage::Fetch))
        };
        let progress = locket.progress("b", "b's build and fetch", fetched).await;
        let both = BTreeSet::from([Stage::Build, Stage::Fetch]);
        assert!(stages(&progress).is_superset(&both), "{progress:?}");
        let built = |progress: &[Record<protocol::Progress>]| progress.iter().any(at(Stage::Build));
        let progress = locket.progress("m", "m's build", built).await;
        assert!(!stages(&progress).contains(&Stage::Fetch), "{progress:?}");
        let ids: Vec<Id<Host>> = locket.hosts.values().map(|host| host.id).collect();
        locket
            .progressed("no progress outstanding", |folds, progresses| {
                ids.iter()
                    .all(|id| folds.progress(progresses, *id).is_none())
            })
            .await;
        let planned = fixture.planned(async |planned, _| changes(&planned.expect("the plan").0));
        let planned = planned.await;
        let unchanged = planned.values().all(|change| *change == Change::Unchanged);
        assert!(unchanged, "{planned:?}");
        locket.quiet(&[]);
    })
    .await;
}

/// An edit of a converged locket's declaration: modules a host lists beside `base`, or the
/// plaintext of the greeting `b` reads.
#[derive(Debug, Clone, Copy)]
enum Edit {
    Modules(&'static str, &'static [&'static str]),
    Greeting(&'static str),
}

/// What follows the `deploy` of an edit: every host runs its declared system, the hosts it plans
/// unchanged appending no `Status`, and `b` opens the greeting's plaintext; or each host named
/// fails at its stage, once, and keeps the system it ran.
#[derive(Debug, Clone, Copy)]
enum Then {
    Converges,
    Fails(&'static [(&'static str, Stage)]),
}

/// Deploys a converged locket, then, for each of `steps`, applies its edits and deploys: the
/// `deploy` plans the hosts named changed and the others unchanged, exits with the code, and is
/// followed by what [`Then`] says. Requires the warnings logged to be `warnings`.
async fn edited(steps: &[(&[Edit], &[&str], ExitCode, Then)], warnings: &[(&str, &str)]) {
    scenario(async |mut fixture| {
        fixture.deploy().await;
        fixture.converged().await;
        let mut ran = BTreeMap::new();
        for (host, node) in &fixture.locket.hosts {
            let statuses = fixture.locket.statuses(host).await;
            ran.insert(host.clone(), (node.running(), statuses, node.starts()));
        }
        let mut greeting = "first";
        for (edits, changed, code, then) in steps {
            for edit in *edits {
                match edit {
                    Edit::Modules(host, modules) => fixture.declare(host, modules),
                    Edit::Greeting(plaintext) => {
                        fixture.seal(GREETING, plaintext);
                        greeting = plaintext;
                    }
                }
            }
            let deployed = fixture.deploy().await;
            assert_eq!(deployed.code, *code);
            let changed = BTreeSet::from_iter(changed.iter().copied());
            assert_eq!(deployed.planned(Change::Changes), changed);
            let locket = &fixture.locket;
            match then {
                Then::Converges => {
                    fixture.converged().await;
                    let b = &locket.hosts["b"];
                    eventually("b to open the greeting", || {
                        b.opened("greeting").as_deref() == Some(greeting)
                    })
                    .await;
                    for (host, (_, statuses, starts)) in &ran {
                        if host == "b" && greeting != "first" {
                            assert!(locket.hosts[host].starts() > *starts, "b restarted");
                        } else if !changed.contains(host.as_str()) {
                            assert_eq!(&locket.statuses(host).await, statuses, "{host}");
                        }
                    }
                }
                Then::Fails(failures) => {
                    let newest = locket.records::<Declaration>().await;
                    let newest = newest.last().expect("a declaration").offset;
                    for (host, stage) in *failures {
                        let node = &locket.hosts[*host];
                        let own = HOSTS.contains(&(*host, "aarch64-darwin"));
                        if *stage == Stage::Build && !own {
                            // `a` builds this host's system; `deploy` may end on another host's
                            // failure before `a` appends its `Deploy`.
                            let id = node.id;
                            locket
                                .until("the builder's failed deploy", |folds| {
                                    folds.deploy(id).is_some_and(|deploy| {
                                        deploy.payload.declaration == newest
                                            && deploy.payload.result.is_err()
                                    })
                                })
                                .await;
                        } else {
                            settle().await;
                            let system = locket.declared(host).await;
                            assert_eq!(failed(&locket.statuses(host).await, &system), 1, "{host}");
                        }
                        locket.stopped(host, *stage).await;
                        assert_eq!(node.running(), ran[*host].0, "{host}");
                    }
                }
            }
        }
        fixture.locket.quiet(warnings);
    })
    .await;
}

// A module added to `b` plans `b` changed and the other hosts unchanged; `deploy` exits 0 once
// `b` runs the system that lists it, and `a` and `m` append no `Status`.
#[tokio::test]
async fn change() {
    let added = Edit::Modules("b", &["reader", "extra"]);
    edited(
        &[(&[added], &["b"], ExitCode::SUCCESS, Then::Converges)],
        &[],
    )
    .await;
}

// A secret resealed alone changes `b`'s system, which reads it: `b` switches, its process starts
// again, and opens the new plaintext.
#[tokio::test]
async fn secret() {
    let resealed = Edit::Greeting("second");
    edited(
        &[(&[resealed], &["b"], ExitCode::SUCCESS, Then::Converges)],
        &[],
    )
    .await;
}

// A system that fails to build: `a`'s build for `b` appends a failed `Deploy`, and `m`, which
// builds its own, appends a failed `Status`, once; `deploy` exits 1, `b` and `m` keep the systems
// they ran, and each one's progress stops at the build. The failure stands until the next
// `Declaration`: the repaired declaration converges.
#[tokio::test]
async fn failed_build() {
    let unbuildable = [
        Edit::Modules("b", &["reader", "unbuildable"]),
        Edit::Modules("m", &["unbuildable"]),
    ];
    let repaired = [Edit::Modules("b", &["reader"]), Edit::Modules("m", &[])];
    let failures = Then::Fails(&[("b", Stage::Build), ("m", Stage::Build)]);
    let steps: [(&[Edit], &[&str], _, _); 2] = [
        (&unbuildable, &["b", "m"], ExitCode::FAILURE, failures),
        (&repaired, &["b", "m"], ExitCode::SUCCESS, Then::Converges),
    ];
    edited(&steps, &[("a", "unbuildable"), ("m", "unbuildable")]).await;
}

// A system that fails to switch: `b` appends one failed `Status` and keeps the system it ran, its
// progress stopped at the switch, `deploy` exits 1, and the failure is not tried again while its
// declaration is the newest. The repaired declaration converges.
#[tokio::test]
async fn failed_switch() {
    let broken = [Edit::Modules("b", &["reader", "broken"])];
    let repaired = [Edit::Modules("b", &["reader"])];
    let steps: [(&[Edit], &[&str], _, _); 2] = [
        (
            &broken,
            &["b"],
            ExitCode::FAILURE,
            Then::Fails(&[("b", Stage::Switch)]),
        ),
        (&repaired, &["b"], ExitCode::SUCCESS, Then::Converges),
    ];
    edited(&steps, &[("b", "failed to switch")]).await;
}

// A store host the accounts section restarted is asked again until it answers: with every store
// host down, `reachable` refuses at once when none was restarted, and returns the hosts once they
// are up when they were.
#[tokio::test]
async fn a_restarted_store_host_is_waited_for() {
    scenario(async |fixture| {
        let declaration = fixture.declaration();
        let endpoint = loopback(&fixture.locket.lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let root = fixture.locket.root();
        let reach = Reach::declared(&declaration, &root, endpoint).await;
        let reach = reach.expect("the locket's reach");
        let stores: BTreeSet<Name> = declaration.topology().roles().store().cloned().collect();
        let nodes = || {
            stores
                .iter()
                .map(|host| &fixture.locket.hosts[host.as_str()])
        };
        for node in nodes() {
            node.stop().await;
        }
        let refused = reachable(&declaration, &reach, &BTreeSet::new()).await;
        assert!(refused.is_err(), "no store host answers");
        let starting = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            for node in nodes() {
                node.start().await;
            }
        };
        let (answered, ()) = tokio::join!(reachable(&declaration, &reach, &stores), starting);
        assert!(
            !answered
                .expect("the store hosts answer once restarted")
                .is_empty()
        );
        reach.endpoint().close().await;
        fixture.locket.quiet(&[]);
    })
    .await;
}

/// The `Declaration`s and `Deploy`s the log holds, and the `Status`es `b` appended.
async fn held(
    locket: &Locket,
) -> (
    Vec<Record<Declaration>>,
    Vec<Record<protocol::Deploy>>,
    Vec<protocol::Status>,
) {
    (
        locket.records().await,
        locket.records().await,
        locket.statuses("b").await,
    )
}

// `a`, the log's host, stops and starts again over its state directory, and so does `b`; then
// each one's state directory is emptied of all but the log and the blob store while its process
// is stopped. Each keeps the system it ran, the log holds every record it held, and `b` appends
// no `Status` and keeps its secrets opened. `a`'s out-links stay gone until the next `deploy`,
// which plans every host unchanged and whose `Declaration` `a` builds each system for again,
// linking it, and a fold that ran across the outages reads it.
#[tokio::test]
async fn wiped_state() {
    scenario(async |fixture| {
        let locket = &fixture.locket;
        fixture.deploy().await;
        fixture.converged().await;
        eventually("a's out-links", || locket.hosts["a"].links().len() == 2).await;
        let before = held(locket).await;
        let mut following = locket.folds().await;
        for host in ["a", "b"] {
            let node = &locket.hosts[host];
            let running = node.running();
            node.stop().await;
            node.start().await;
            node.wipe().await;
            settle().await;
            assert_eq!(node.running(), running, "{host}");
        }
        assert_eq!(locket.hosts["a"].links(), BTreeSet::new());
        assert_eq!(
            locket.hosts["b"].opened("greeting").as_deref(),
            Some("first")
        );
        let after = held(locket).await;
        assert!(after.0.starts_with(&before.0) && after.1.starts_with(&before.1));
        assert_eq!(after.2, before.2);
        let deployed = fixture.deploy().await;
        assert_eq!(deployed.code, ExitCode::SUCCESS);
        unchanged(&deployed);
        let held = before.0.last().expect("a declaration").offset;
        let a = locket.hosts["a"].id;
        locket
            .until("a to build each system again", |folds| {
                folds
                    .declaration()
                    .is_some_and(|newest| newest.offset > held)
                    && folds.unbuilt(a).is_empty()
            })
            .await;
        eventually("a's out-links again", || {
            locket.hosts["a"].links().len() == 2
        })
        .await;
        let newer = following.wait_for(|folds| {
            folds
                .declaration()
                .is_some_and(|newest| newest.offset > held)
        });
        let newer = tokio::time::timeout(WAIT, newer).await;
        newer
            .expect("the fold reads the new declaration")
            .expect("the fold");
        assert_eq!(locket.statuses("b").await, before.2);
        locket.quiet(&[]);
    })
    .await;
}

// An interrupt while `deploy` follows the locket, `b` yet to converge with its process stopped,
// ends it with 130, and the hosts converge after. A fetch from `deploy`'s store under way as it
// exits fails.
#[tokio::test]
async fn interruption() {
    scenario(async |fixture| {
        fixture.locket.hosts["b"].stop().await;
        let deployed = fixture.deploy_until(std::future::ready(Ok(()))).await;
        assert_eq!(deployed.code, ExitCode::from(130));
        fixture.locket.hosts["b"].start().await;
        fixture.converged().await;
        fixture.locket.quiet(&[("test", "get request failed")]);
    })
    .await;
}
