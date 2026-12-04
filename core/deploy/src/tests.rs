//! The plan, its refusals and how they print, and what follows them: decisions taken before
//! anything changes, each a pure function of what a run declared and observed, over a fake
//! evaluation, fake providers and fake drivers. `locket.rs` runs the stages against hosts.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use async_trait::async_trait;
use build::Evaluate;
use control::job::{Jobs, Runs};
use control::{Build, Closure, Declaration, Folds, Grant, Roles, Statuses, Topology};
use declaration::{Host, Locket};
use expect_test::expect;
use identity::{EndpointId, Name, Root, Seed};
use log::{Offset, Record};
use nix::test_utils::Store;
use nix::{Derivation, Platform, System};
use provider::{
    Action, Driver, Existing, Image, Machine, Outcome, Provider, Required, Requirements,
};

use crate::evaluate::{self, Declared};
use crate::observe::{self, Observed};
use crate::provide::{self, Provided};
use crate::render::{self, Layout};
use crate::{Consent, Exit, Feature, Linked, Plan, Refusal, follow, plan};

/// The platform every host of a test states: a label, as a test's store builds any.
pub(crate) const PLATFORM: Platform = Platform::X86_64Linux;

/// Returns the name `text`.
pub(crate) fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Returns the locket `test` of `hosts`, each a host and what its table states beside its
/// `system`, with `store` its store hosts, written in `dir` and opened under `root`.
pub(crate) fn locket(
    dir: &std::path::Path,
    root: &Seed<Root>,
    hosts: &[(&str, &str)],
    store: &[&str],
) -> Locket {
    let store: Vec<String> = store.iter().map(|host| format!("\"{host}\"")).collect();
    let mut file = format!(
        "[locket]\nname = \"test\"\nnixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
         state-version = {{ nixos = \"26.11\" }}\n\n[roles]\nstore = [{}]\n",
        store.join(", ")
    );
    for (host, table) in hosts {
        file.push_str(&format!(
            "\n[hosts.{host}]\nsystem = \"{PLATFORM}\"\n{table}\n"
        ));
    }
    let path = dir.join(declaration::LOCKET);
    fs_err::write(&path, file).expect("the locket's file");
    Locket::open(&path, root).expect("the locket opens")
}

/// What the fake evaluation declares of a host: its system's text, or its build's failure; its
/// units; and what it requires of the world.
#[derive(Debug, Clone)]
pub(crate) struct Declares {
    pub(crate) built: Result<String, String>,
    pub(crate) units: BTreeSet<Name>,
    pub(crate) requirements: Requirements,
}

impl Declares {
    /// Returns a host whose system holds `text`, with `units`.
    pub(crate) fn new(text: impl Into<String>, units: &[&str]) -> Declares {
        Declares {
            built: Ok(text.into()),
            units: units.iter().map(|unit| name(unit)).collect(),
            requirements: Requirements::default(),
        }
    }
}

/// An evaluation of a locket's hosts as each [`Declares`]: a system is a derivation in `store`
/// named `nixos-system-<host>-26.11`, built to its text.
#[derive(Debug)]
pub(crate) struct Fake {
    pub(crate) store: Store,
    pub(crate) hosts: Mutex<BTreeMap<String, Declares>>,
}

impl Fake {
    /// Returns the evaluation of `hosts` into `store`.
    pub(crate) fn new(store: Store, hosts: &[(&str, Declares)]) -> Fake {
        let hosts = hosts
            .iter()
            .map(|(host, declares)| ((*host).to_owned(), declares.clone()));
        Fake {
            store,
            hosts: Mutex::new(hosts.collect()),
        }
    }

    /// Has `host` declare `declares` from now on.
    pub(crate) fn set(&self, host: &str, declares: Declares) {
        let mut hosts = self.hosts.lock().expect("the hosts");
        hosts.insert(host.to_owned(), declares);
    }

    fn declares(&self, host: &Host) -> Declares {
        let hosts = self.hosts.lock().expect("the hosts");
        hosts[host.name().as_str()].clone()
    }

    /// Returns the derivation of `host`'s system, held in the store.
    pub(crate) fn derivation(&self, host: &str) -> Derivation<System> {
        let built = self.hosts.lock().expect("the hosts")[host].built.clone();
        self.store
            .derivation(&format!("nixos-system-{host}-26.11"), built)
    }
}

#[async_trait]
impl Evaluate for Fake {
    async fn system(&self, host: &Host) -> build::Result<Derivation<System>> {
        Ok(self.derivation(host.name().as_str()))
    }

    async fn configuration(&self, host: &Host) -> build::Result<build::System> {
        let declares = self.declares(host);
        let units = declares.units.iter().map(|unit| {
            let built = build::Unit {
                service: format!("locket-{unit}"),
                grant: Grant::default(),
            };
            (unit.clone(), built)
        });
        Ok(build::System {
            units: units.collect(),
            requirements: declares.requirements,
            ..build::System::default()
        })
    }

    async fn image(&self, host: &Host) -> build::Result<Derivation<build::Image>> {
        let name = format!("image-{}", host.name());
        Ok(self.store.derivation(&name, Ok(name.clone())))
    }

    async fn base_image(&self, host: &Host) -> build::Result<Derivation<build::Image>> {
        Ok(self
            .store
            .derivation("base-image", Ok(host.system().to_string())))
    }

    async fn requirements(&self) -> build::Result<Requirements> {
        Ok(Requirements::default())
    }
}

/// A driver of the kind `cloud` whose machines exist where `made` names them.
#[derive(Debug, Default)]
pub(crate) struct Cloud {
    pub(crate) made: Mutex<BTreeMap<Name, Machine>>,
}

#[async_trait]
impl Driver for Cloud {
    fn kind(&self) -> &'static str {
        "cloud"
    }

    async fn observe(&self, host: &provider::Host) -> provider::Result<Option<Machine>> {
        Ok(self
            .made
            .lock()
            .expect("the machines")
            .get(&host.name)
            .cloned())
    }

    async fn create(
        &self,
        host: &provider::Host,
        _: &Image,
        _: &identity::Credential<identity::Host>,
    ) -> provider::Result<Machine> {
        let machine = Machine {
            id: format!("instance-{}", host.name),
            differences: Vec::new(),
        };
        let mut made = self.made.lock().expect("the machines");
        made.insert(host.name.clone(), machine.clone());
        Ok(machine)
    }

    async fn reach(&self, host: &provider::Host) -> provider::Result<provider::Reach> {
        Err(provider::Error::Unreachable {
            host: host.name.clone(),
        })
    }
}

/// A provider named `accounts` whose plan is `plan`, and which records each change it makes.
#[derive(Debug, Default)]
pub(crate) struct Accounts {
    pub(crate) plan: provider::Plan,
    pub(crate) applied: Mutex<Vec<String>>,
}

#[async_trait]
impl Provider for Accounts {
    fn name(&self) -> &'static str {
        "accounts"
    }

    async fn plan(&self, _: &Required) -> provider::Result<provider::Plan> {
        Ok(self.plan.clone())
    }

    async fn apply(
        &self,
        _: &Required,
        plan: &provider::Plan,
        report: &mut (dyn for<'c> FnMut(&'c provider::Change, &'c Outcome) + Send),
    ) -> provider::Result<()> {
        for change in &plan.changes {
            self.applied
                .lock()
                .expect("the changes")
                .push(change.object.clone());
            report(change, &Outcome::Done(None));
        }
        Ok(())
    }
}

/// The feature that links the drivers of `hypervisor`, as a binary built without it names it.
pub(crate) const HYPERVISOR: Feature = Feature {
    name: "hypervisor",
    kinds: &["hypervisor"],
    provides: false,
};

/// The feature that links the provider of accounts.
pub(crate) const ACCOUNTS: Feature = Feature {
    name: "accounts",
    kinds: &["cloud"],
    provides: true,
};

/// Returns `text` with each short digest, `(` and eight characters and `)`, as `(…)`.
pub(crate) fn masked(text: &str) -> String {
    let mut masked = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('(') {
        let (before, after) = rest.split_at(open);
        masked.push_str(before);
        let digest = after.get(1..9).filter(|digest| {
            digest.chars().all(|c| c.is_ascii_alphanumeric()) && after.get(9..10) == Some(")")
        });
        match digest {
            Some(_) => {
                masked.push_str("(…)");
                rest = &after[10..];
            }
            None => {
                masked.push('(');
                rest = &after[1..];
            }
        }
    }
    masked.push_str(rest);
    masked
}

/// A locket of hosts `a`, `b` and `c`, `a` the store host and builder, evaluated by a fake into
/// a store of its own.
struct Planned {
    dir: tempfile::TempDir,
    root: Seed<Root>,
    locket: Locket,
    fake: Fake,
}

impl Planned {
    fn new(hosts: &[(&str, &str)]) -> Planned {
        let dir = tempfile::tempdir().expect("a directory");
        let root = Seed::<Root>::generate();
        let locket = locket(dir.path(), &root, hosts, &["a"]);
        let store = Store::serve(&dir.path().join("nix.sock"));
        let declares = hosts.iter().map(|(host, _)| {
            let units: &[&str] = if *host == "a" { &["builder"] } else { &[] };
            (*host, Declares::new(format!("{host} 1"), units))
        });
        let fake = Fake::new(store, &declares.collect::<Vec<_>>());
        Planned {
            dir,
            root,
            locket,
            fake,
        }
    }

    async fn declared(&self) -> Declared {
        let declared = evaluate::evaluate(&self.locket, &self.root, &self.fake).await;
        declared.expect("the locket evaluates")
    }

    /// Returns the `Declaration` of `declared`, at offset 4 of a log, at 09:00.
    fn record(&self, declared: &Declared) -> Record<Declaration> {
        let builds = declared.hosts.values().map(|host| {
            let build = Build {
                derivation: host.derivation.clone(),
                closure: Closure::from([0; 32]),
                platform: host.platform,
            };
            (host.id, build)
        });
        let declaration = Declaration::new(declared.topology.clone(), builds.collect());
        Record {
            offset: Offset::from(4),
            time: "2026-11-18T09:00:00.25Z".parse().expect("a time"),
            author: EndpointId::from(declared.hosts[&name("a")].id),
            payload: declaration.expect("a declaration"),
        }
    }
}

/// Returns what a run observed: `newest` in the log, and each host of `declared` made.
async fn observed(declared: &Declared, newest: Option<Record<Declaration>>) -> Observed {
    let folds = Folds::of(
        newest,
        Jobs::default(),
        Runs::default(),
        Statuses::default(),
    );
    let existing: &dyn Driver = &Existing;
    let drivers = declared
        .hosts
        .keys()
        .map(|host| (host.clone(), existing))
        .collect();
    Observed {
        log: Some(folds),
        held: BTreeMap::new(),
        machines: observe::machines(declared, &drivers).await,
    }
}

/// Returns the plans of no provider.
fn unprovided() -> Provided<'static> {
    Provided { plans: Vec::new() }
}

// Against the log's newest `Declaration` each host is a line: `a`, whose system is the one the
// log holds, unchanged with its version; `b`, whose system differs, changed; `c`, which the log
// does not name, new; and `d`, which the log names and the locket no longer does, removed after
// the declared hosts. The heading names the locket and the time of the newest `Declaration`, and
// the totals count each mark.
#[tokio::test]
async fn plan_is_one_line_per_host_against_the_newest_declaration() {
    let planned = Planned::new(&[("a", ""), ("b", ""), ("c", ""), ("d", "")]);
    let mut held = planned.declared().await;
    held.hosts.remove(&name("c"));
    let mut hosts = held.topology.hosts().clone();
    hosts.remove(&name("c"));
    let units = held.topology.units().to_vec();
    let roles = Roles::new(vec![name("a")]).expect("the roles");
    held.topology = Topology::new(hosts, roles, units).expect("a topology");
    planned.fake.set("b", Declares::new("b 2", &[]));
    planned.fake.hosts.lock().expect("the hosts").remove("d");
    let record = planned.record(&held);

    let locket = locket(
        planned.dir.path(),
        &planned.root,
        &[("a", ""), ("b", ""), ("c", "")],
        &["a"],
    );
    let declared = evaluate::evaluate(&locket, &planned.root, &planned.fake).await;
    let declared = declared.expect("the locket evaluates");
    let observed = observed(&declared, Some(record)).await;
    let plan = Plan::new(&declared, &observed, &unprovided(), &Linked::default());
    let plan = plan.expect("a plan");
    assert!(plan.changes());
    assert!(plan.absent().is_empty());
    let rendered = render::plain(&plan.render(&unprovided(), &Layout::default()));
    expect![[r#"
        machines  test · 2026-11-18T09:00:00Z
          = a  26.11 (…)
          ~ b  26.11 (…)
          + c  new (…)
          - d  26.11 (…)

          1 host new · 1 host changes · 1 host removed · 1 host unchanged
    "#]]
    .assert_eq(&masked(&rendered));
}

// A plan against a log that holds the declared systems changes nothing and says so; against a
// log that did not answer, every host is new and the heading says why.
#[tokio::test]
async fn an_unchanged_plan_is_no_changes_and_an_unanswered_log_plans_every_host_new() {
    let planned = Planned::new(&[("a", ""), ("b", "")]);
    let declared = planned.declared().await;
    let record = planned.record(&declared);
    let observed = observed(&declared, Some(record)).await;
    let plan = Plan::new(&declared, &observed, &unprovided(), &Linked::default());
    let plan = plan.expect("a plan");
    assert!(!plan.changes());
    let rendered = render::plain(&plan.render(&unprovided(), &Layout::default()));
    expect![[r#"
        machines  test · 2026-11-18T09:00:00Z
          = a  26.11 (…)
          = b  26.11 (…)

          no changes
    "#]]
    .assert_eq(&masked(&rendered));

    let mut unanswered = observed;
    unanswered.log = None;
    let plan = Plan::new(&declared, &unanswered, &unprovided(), &Linked::default());
    let rendered = render::plain(
        &plan
            .expect("a plan")
            .render(&unprovided(), &Layout::default()),
    );
    expect![[r#"
        machines  test · no store host answered within 30s · every host is new
          + a  new (…)
          + b  new (…)

          2 hosts new
    "#]]
    .assert_eq(&masked(&rendered));
}

// A machine its driver observes absent is new, with its system, and is what `deploy` creates; a
// provider's plan is a section of its own, a line per change and its notes, counted beside the
// hosts.
#[tokio::test]
async fn an_absent_machine_is_new_and_a_provider_plans_its_own_section() {
    let planned = Planned::new(&[
        ("a", ""),
        ("web", "machine = { cloud = { size = \"small\" } }"),
    ]);
    planned.fake.set("web", Declares::new("web 1", &[]));
    let declared = planned.declared().await;
    let cloud = Cloud::default();
    let accounts = Accounts {
        plan: provider::Plan {
            changes: vec![provider::Change {
                action: Action::Create,
                object: String::from("dns/example.com/A/web"),
                differences: Vec::new(),
            }],
            satisfies: BTreeSet::new(),
            notes: vec![String::from("zone `example.com` is held by this account")],
            unchanged: 2,
        },
        ..Accounts::default()
    };
    let linked = Linked {
        providers: vec![&accounts],
        drivers: vec![&Existing, &cloud],
        unlinked: Vec::new(),
    };
    let drivers = plan::drivers(&declared, &linked).expect("each kind's driver");
    let folds = Folds::of(None, Jobs::default(), Runs::default(), Statuses::default());
    let observed = Observed {
        log: Some(folds),
        held: BTreeMap::new(),
        machines: observe::machines(&declared, &drivers).await,
    };
    let provided = provide::plan(&linked.providers, &declared.required).await;
    let plan = Plan::new(&declared, &observed, &provided, &linked).expect("a plan");
    assert_eq!(plan.absent(), [name("web")]);
    let rendered = render::plain(&plan.render(&provided, &Layout::default()));
    expect![[r#"
        machines  test
          + a    new (…)
          + web  new machine (…)

        accounts
          + dns/example.com/A/web
          · note: zone `example.com` is held by this account

          2 hosts new · 1 resource new · 2 resources unchanged
    "#]]
    .assert_eq(&masked(&rendered));
}

// A requirement no provider satisfies, and a machine of a kind no driver makes, are refused
// before anything is observed or changed, each naming the cargo feature that links what is
// missing.
#[tokio::test]
async fn an_unmet_requirement_and_an_unmade_kind_are_refused_naming_the_feature() {
    let planned = Planned::new(&[
        ("a", ""),
        ("guest", "machine = { hypervisor = { host = \"a\" } }"),
    ]);
    planned.fake.set("guest", Declares::new("guest 1", &[]));
    let declared = planned.declared().await;
    let linked = Linked {
        providers: Vec::new(),
        drivers: vec![&Existing],
        unlinked: vec![HYPERVISOR, ACCOUNTS],
    };
    let refused = plan::drivers(&declared, &linked).map(|_| ());
    let Err(Refusal::Unmade {
        host,
        kind,
        feature,
    }) = refused
    else {
        panic!("a kind no driver makes is refused: {refused:?}");
    };
    assert_eq!(
        (host.as_str(), kind.as_str(), feature),
        ("guest", "hypervisor", Some("hypervisor"))
    );

    let planned = Planned::new(&[("a", "")]);
    let mut requires = Declares::new("a 1", &["builder"]);
    requires
        .requirements
        .names
        .insert("mail.example.com".parse().expect("a name"));
    planned.fake.set("a", requires);
    let declared = planned.declared().await;
    let observed = observed(&declared, None).await;
    let refused = Plan::new(&declared, &observed, &unprovided(), &linked).map(|_| ());
    let Err(Refusal::Unmet {
        requirements,
        feature,
    }) = refused
    else {
        panic!("a requirement no provider satisfies is refused: {refused:?}");
    };
    assert_eq!(requirements.len(), 1);
    assert_eq!(feature, Some("accounts"));
}

// The log moves only to a host that holds a copy: naming first a host the newest `Declaration`
// did not have as a store host is refused. A relay other than the one the newest `Declaration`
// states is refused.
#[tokio::test]
async fn a_log_moved_to_an_unreplicated_host_and_a_moved_relay_are_refused() {
    let planned = Planned::new(&[("a", ""), ("b", "")]);
    let declared = planned.declared().await;
    let record = planned.record(&declared);
    let mut moved = declared.clone();
    let roles = Roles::new(vec![name("b")]).expect("the roles");
    let units = moved.topology.units().to_vec();
    moved.topology =
        Topology::new(moved.topology.hosts().clone(), roles, units).expect("a topology");
    let observed = observed(&declared, Some(record)).await;
    let refused = Plan::new(&moved, &observed, &unprovided(), &Linked::default()).map(|_| ());
    assert!(
        matches!(
            refused,
            Err(Refusal::Declaration(control::Error::Unreplicated { .. }))
        ),
        "{refused:?}"
    );

    let mut relayed = declared;
    relayed.relay = Some("https://relay.example.com".parse().expect("a relay"));
    let refused = Plan::new(&relayed, &observed, &unprovided(), &Linked::default()).map(|_| ());
    assert!(matches!(refused, Err(Refusal::Relay { .. })), "{refused:?}");
}

// `deploy` asks before a plan that changes something, `make these changes?`, unless given
// `--yes`; before one that reboots a host it asks naming the hosts, under `--yes` too, unless
// also given `--reboot`. Nothing changing asks nothing.
#[test]
fn a_reboot_is_asked_for_unless_told() {
    let ask = |changes, reboots: &[&str], consent: Consent| {
        let reboots: Vec<Name> = reboots.iter().map(|host| name(host)).collect();
        consent.question(changes, &reboots)
    };
    let none = Consent::default();
    let yes = Consent {
        changes: true,
        reboots: false,
    };
    let both = Consent {
        changes: true,
        reboots: true,
    };
    assert_eq!(ask(false, &[], none), None);
    assert_eq!(ask(true, &[], yes), None);
    assert_eq!(ask(true, &["a", "b"], both), None);
    let asked = [ask(true, &[], none), ask(true, &["a", "b"], yes)];
    let asked: Vec<String> = asked
        .into_iter()
        .flatten()
        .map(|(question, help)| format!("{question}\nhelp: {help}"))
        .collect();
    expect![[r#"
        make these changes?
        help: pass `--yes` to deploy without the question
        make these changes, rebooting `a`, `b`?
        help: pass `--yes --reboot` to deploy and reboot without the question"#]]
    .assert_eq(&asked.join("\n"));
}

// With no terminal to ask at, a deploy that would ask is refused, naming the flag; a test's
// standard input is no terminal.
#[tokio::test]
async fn a_deploy_without_a_terminal_to_ask_is_refused() {
    let asked = crate::ask(String::from("make these changes?"), "pass `--yes`").await;
    let error = asked.expect_err("no terminal to ask at");
    assert!(matches!(
        error.downcast_ref::<Refusal>(),
        Some(Refusal::Unasked { .. })
    ));
}

// A command's exit code is the outcome of the records it followed: 0 converged, 1 failed, 75
// still converging; 2 a refused command line and 130 an interrupt.
#[test]
fn exit_code_is_the_records_outcome() {
    let outcomes = [
        control::Outcome::Converged,
        control::Outcome::Failed,
        control::Outcome::Converging,
    ];
    let codes: Vec<u8> = outcomes
        .into_iter()
        .map(|o| u8::from(Exit::from(o)))
        .collect();
    assert_eq!(codes, [0, 1, 75]);
    assert_eq!(u8::from(Exit::Usage), 2);
    assert_eq!(u8::from(Exit::Interrupted), 130);
}

// Each refusal is one line naming what is refused, and its help what to do.
#[test]
fn refusals_render() {
    let refusals = [
        Refusal::Unmade {
            host: name("guest"),
            kind: String::from("hypervisor"),
            feature: Some("hypervisor"),
        },
        Refusal::Unmet {
            requirements: vec![provider::Requirement::Name {
                host: Some(name("mail")),
                name: "mail.example.com".parse().expect("a name"),
            }],
            feature: Some("accounts"),
        },
        Refusal::Relay {
            declared: Some("https://relay.example.com".parse().expect("a relay")),
            held: None,
        },
        Refusal::Superseded,
        Refusal::Unread,
        Refusal::Unasked {
            help: "pass `--yes` to deploy without the question",
        },
    ];
    let rendered: Vec<String> = refusals
        .into_iter()
        .map(|refusal| render::rendered(&anyhow::Error::from(refusal)))
        .collect();
    expect![[r#"
        no driver makes machine `hypervisor` of host `guest`
        help: build `locket` with its cargo feature `hypervisor`
        no provider satisfies name `mail.example.com` of `mail`
        help: build `locket` with its cargo feature `accounts`
        relay `https://relay.example.com/` differs from n0's, which the log's declaration states; moving the relay is not built
        superseded by another deploy
        help: run `locket diff` again
        the log answered once the plan was made, holding a `Declaration` the plan did not read; deploy again
        standard input is not a terminal
        help: pass `--yes` to deploy without the question"#]]
    .assert_eq(&rendered.join("\n"));
}

// A host's line says where it is on its way and what it ran last: building, switching, running
// since its `Status`, or failed with the first line of its error.
#[tokio::test]
async fn a_host_line_is_its_phase_and_the_system_it_runs() {
    let planned = Planned::new(&[("a", "")]);
    let declared = planned.declared().await;
    let record = planned.record(&declared);
    let id = declared.hosts[&name("a")].id;
    let system = declared.hosts[&name("a")].system();
    let status = |result: Result<(), String>| Record {
        offset: Offset::from(6),
        time: "2026-11-18T09:05:00Z".parse().expect("a time"),
        author: EndpointId::from(id),
        payload: control::Status::new(system.clone(), result),
    };
    let mut lines = Vec::new();
    let mut statuses = Statuses::default();
    for status in [
        None,
        Some(status(Ok(()))),
        Some(status(Err(String::from("activation failed")))),
    ] {
        if let Some(status) = status {
            statuses = Statuses::default();
            statuses.insert(status);
        }
        let folds = Folds::of(
            Some(record.clone()),
            Jobs::default(),
            Runs::default(),
            statuses.clone(),
        );
        let line = follow::line(&name("a"), id, &folds.borrow(), &Layout::default());
        lines.push(render::plain(
            &Layout::default().table([&line.name]).line(&line),
        ));
    }
    expect![[r#"
          … a  building
          ✓ a  26.11 (…) since 2026-11-18T09:05:00Z
          ✗ a  switch: activation failed"#]]
    .assert_eq(&masked(&lines.join("\n")));
}

// A diagnostic's store paths are named by their names alone.
#[test]
fn a_step_names_store_paths_by_their_names() {
    let line = "building '/nix/store/0123456789abcdfghijklmnpqrsvwxyz-locket-0.64.0.drv':";
    let words: Vec<String> = line.split(' ').map(follow::stored).collect();
    assert_eq!(words.join(" "), "building 'locket-0.64.0':");
}
