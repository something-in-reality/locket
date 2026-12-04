//! The plan, its refusals and how they print, and what follows them: decisions taken before
//! anything changes, each a pure function of what a run declared and observed, over a fake
//! evaluation, fake providers and fake drivers. `locket.rs` runs the stages against hosts.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use build::Evaluate;
use control::job::{Job, Jobs, Run, Runs, State};
use control::{
    Build, Change, Closure, Declaration, Folds, Grant, Roles, Status, Statuses, Topology,
};
use declaration::{Host, Locket};
use expect_test::expect;
use identity::{EndpointId, Name, Root, Seed};
use log::{Offset, Record};
use nix::test_utils::Store;
use nix::{Derivation, Platform, StorePath, System};
use provider::{
    Action, Boot, Driver, Existing, Machines, Outcome, Provider, Required, Requirements, Stage,
};

use crate::evaluate::{self, Declared};
use crate::machines::{self, Driven};
use crate::observe::Observed;
use crate::plan::Against;
use crate::provide::{self, Provided};
use crate::render::{self, Layout, Live};
use crate::{Exit, Feature, Linked, Plan, Refusal, Unmet, follow, plan};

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
         state-version = {{ nixos = \"26.11\" }}\nstore = [{}]\n",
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

    async fn base_image(&self, host: &Host) -> build::Result<StorePath> {
        let image: Derivation<System> =
            (self.store).derivation("base-image", Ok(host.system().to_string()));
        Ok(image.out_path().clone())
    }
}

/// A driver of the kind `cloud` whose machines exist where `made` names them, each with the size
/// its table stated, and whose machines of the hosts `away` do not answer.
#[derive(Debug, Default)]
pub(crate) struct Cloud {
    pub(crate) made: Mutex<BTreeMap<Name, String>>,
    pub(crate) away: BTreeSet<Name>,
}

/// Returns the size `host`'s table of kind `cloud` states.
fn size(host: &provider::Host) -> Option<String> {
    let table = host
        .machine
        .as_ref()
        .filter(|table| table.kind == "cloud")?;
    let size = table.value.get("size").and_then(toml::Value::as_str);
    Some(size.unwrap_or_default().to_owned())
}

#[async_trait]
impl Driver for Cloud {
    fn kind(&self) -> &'static str {
        "cloud"
    }

    async fn plan(&self, required: &Required) -> provider::Result<Machines> {
        let made = self.made.lock().expect("the machines");
        let change = |action, differences: Vec<String>, host: &Name| provider::Change {
            action,
            object: format!("cloud/{host}"),
            differences,
        };
        let mut changes = BTreeMap::new();
        let mut unavailable = BTreeMap::new();
        for host in required.hosts.values() {
            let Some(size) = size(host) else { continue };
            if self.away.contains(&host.name) {
                let error = provider::Error::Unavailable {
                    what: host.name.to_string(),
                    source: Box::new(io::Error::from(io::ErrorKind::TimedOut)),
                };
                unavailable.insert(host.name.clone(), Arc::new(error));
                continue;
            }
            match made.get(&host.name) {
                None => changes.insert(
                    host.name.clone(),
                    change(Action::Create, vec![], &host.name),
                ),
                Some(made) if *made != size => {
                    let difference = format!("size: {made} -> {size}");
                    changes.insert(
                        host.name.clone(),
                        change(Action::Update, vec![difference], &host.name),
                    )
                }
                Some(_) => None,
            };
        }
        for host in made.keys() {
            if !required.hosts.contains_key(host) {
                let deletes = vec![String::from("deletes its disks")];
                changes.insert(host.clone(), change(Action::Delete, deletes, host));
            }
        }
        Ok(Machines {
            changes,
            unavailable,
            ..Machines::default()
        })
    }

    async fn apply(
        &self,
        required: &Required,
        host: &Name,
        change: &provider::Change,
        boot: Option<Boot<'_>>,
        report: &mut (dyn FnMut(Stage) + Send),
    ) -> provider::Result<Outcome> {
        report(Stage::Enters(format!(
            "waiting on the cloud to make `{host}`"
        )));
        let mut made = self.made.lock().expect("the machines");
        match change.action {
            Action::Delete => {
                made.remove(host);
                Ok(Outcome::Done(None))
            }
            _ => {
                assert_eq!(boot.is_some(), change.action == Action::Create);
                let size = size(&required.hosts[host]).expect("a machine of kind `cloud`");
                made.insert(host.clone(), size);
                Ok(Outcome::Done(Some(format!("instance-{host}"))))
            }
        }
    }

    async fn reach(&self, host: &provider::Host) -> provider::Result<provider::Reach> {
        Err(provider::Error::Unreachable {
            host: host.name.clone(),
        })
    }

    async fn console(&self, host: &provider::Host) -> provider::Result<String> {
        Ok(format!("{} booted\n", host.name))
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
    _store: tempfile::TempDir,
    root: Seed<Root>,
    locket: Locket,
    fake: Fake,
}

impl Planned {
    fn new(hosts: &[(&str, &str)]) -> Planned {
        let dir = tempfile::tempdir().expect("a directory");
        let root = Seed::<Root>::generate();
        let locket = locket(dir.path(), &root, hosts, &["a"]);
        let socket = tempfile::tempdir().expect("a directory");
        let store = Store::serve(&socket.path().join("nix.sock"));
        let declares = hosts.iter().map(|(host, _)| {
            let units: &[&str] = if *host == "a" { &["builder"] } else { &[] };
            (*host, Declares::new(format!("{host} 1"), units))
        });
        let fake = Fake::new(store, &declares.collect::<Vec<_>>());
        Planned {
            dir,
            _store: socket,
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

/// Returns what a run observed: `newest` in the log.
fn observed(newest: Option<Record<Declaration>>) -> Observed {
    let folds = Folds::of(
        newest,
        Jobs::default(),
        Runs::default(),
        Statuses::default(),
    );
    Observed {
        log: Some(folds),
        held: BTreeMap::new(),
    }
}

/// Returns each host of `plan` and its change.
fn changes(plan: &Plan) -> Vec<(&str, Change)> {
    let hosts = plan.hosts.iter();
    hosts
        .map(|host| (host.host.as_str(), host.change))
        .collect()
}

/// Returns the plans of no provider.
fn unprovided() -> Provided<'static> {
    Provided { plans: Vec::new() }
}

/// Returns the plans of no driver.
fn undriven() -> Driven<'static> {
    Driven { plans: Vec::new() }
}

// Against the log's newest `Declaration` each host is unchanged where its system is the one the
// log holds, changes where it differs, and is new where the log does not name it; a host the log
// names and the locket no longer does is removed, after the declared hosts.
#[tokio::test]
async fn plan_is_each_host_against_the_newest_declaration() {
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
    let observed = observed(Some(record.clone()));
    let plan = Plan::new(
        &declared,
        &observed,
        &undriven(),
        &unprovided(),
        &Linked::default(),
    );
    let plan = plan.expect("a plan");
    assert_eq!(plan.against, Against::Newest(Some(record)));
    assert_eq!(
        changes(&plan),
        [
            ("a", Change::Unchanged),
            ("b", Change::Changes),
            ("c", Change::New),
            ("d", Change::Removed),
        ]
    );
    assert!(plan.changes());
    assert!(plan.deletions().is_empty());
}

// A plan against a log that holds the declared systems changes nothing; against a log that did
// not answer, every host is new.
#[tokio::test]
async fn unanswered_log_plans_every_host_new() {
    let planned = Planned::new(&[("a", ""), ("b", "")]);
    let declared = planned.declared().await;
    let record = planned.record(&declared);
    let mut observed = observed(Some(record));
    let plan = |observed: &Observed| {
        let linked = Linked::default();
        Plan::new(&declared, observed, &undriven(), &unprovided(), &linked).expect("a plan")
    };
    let unchanged = plan(&observed);
    assert!(!unchanged.changes());
    assert_eq!(
        changes(&unchanged),
        [("a", Change::Unchanged), ("b", Change::Unchanged)]
    );
    observed.log = None;
    let unanswered = plan(&observed);
    assert_eq!(unanswered.against, Against::Nothing);
    assert_eq!(
        changes(&unanswered),
        [("a", Change::New), ("b", Change::New)]
    );
}

// Against a log that answered, a host has reported once the log holds a `Status` of it, and
// whether a store host has is unknown while the log holds no `Declaration`; against a log that
// did not answer, a store host has not, and whether another has is unknown.
#[tokio::test]
async fn a_host_has_reported_once_the_log_holds_a_status_of_it() {
    let planned = Planned::new(&[("a", ""), ("b", ""), ("c", "")]);
    let declared = planned.declared().await;
    let b = &declared.hosts[&name("b")];
    let mut statuses = Statuses::default();
    statuses.insert(Record {
        offset: Offset::from(5),
        time: "2026-11-18T09:01:00Z".parse().expect("a time"),
        author: EndpointId::from(b.id),
        payload: Status::new(b.system(), Ok(())),
    });
    let mut observed = Observed {
        log: Some(Folds::of(None, Jobs::default(), Runs::default(), statuses)),
        held: BTreeMap::new(),
    };
    let reported = |log: Option<&Folds>| {
        let required = plan::reported(&declared, log);
        (required.hosts.into_iter())
            .map(|(name, host)| (name.to_string(), host.reported))
            .collect::<Vec<_>>()
    };
    let answered = [("a", None), ("b", Some(true)), ("c", Some(false))];
    assert_eq!(
        reported(observed.log.as_ref()),
        answered.map(|(h, r)| (h.to_owned(), r))
    );
    observed.log = None;
    let unanswered = [("a", Some(false)), ("b", None), ("c", None)];
    assert_eq!(
        reported(observed.log.as_ref()),
        unanswered.map(|(h, r)| (h.to_owned(), r))
    );
}

// `deploy` on a Mac brings in the host named as this machine, a Mac's whose machine exists, until
// the log holds a `Status` of it, and where no store host answered; on another machine, and for a
// host of another platform or kind, it brings in none. Its line is a new host's.
#[tokio::test]
async fn a_mac_is_brought_in_until_its_host_reports() {
    let planned = Planned::new(&[("a", ""), ("b", ""), ("c", "")]);
    let mut declared = planned.declared().await;
    let mac = Platform::Aarch64Darwin;
    for host in ["b", "c"] {
        let host = declared.hosts.get_mut(&name(host)).expect("a host");
        host.platform = mac;
    }
    let c = declared.hosts.get_mut(&name("c")).expect("a host");
    c.kind = String::from("hypervisor");
    let b = &declared.hosts[&name("b")];
    let mut statuses = Statuses::default();
    statuses.insert(Record {
        offset: Offset::from(5),
        time: "2026-11-18T09:01:00Z".parse().expect("a time"),
        author: EndpointId::from(b.id),
        payload: Status::new(b.system(), Ok(())),
    });
    let reported = Folds::of(None, Jobs::default(), Runs::default(), statuses);
    let unreported = observed(None).log.expect("a log");
    let brought_in = |log: Option<&Folds>, nodename: &str, platform: Platform| {
        let mut declared = declared.clone();
        declared.required = plan::reported(&declared, log);
        crate::darwin::brought_in(&declared, nodename, platform).map(ToString::to_string)
    };
    let b = Some(String::from("b"));
    assert_eq!(brought_in(Some(&unreported), "b", mac), b);
    assert_eq!(brought_in(None, "b", mac), b);
    assert_eq!(brought_in(Some(&reported), "b", mac), None);
    assert_eq!(brought_in(Some(&unreported), "b", PLATFORM), None);
    assert_eq!(
        brought_in(Some(&unreported), "b", Platform::X86_64Darwin),
        None
    );
    assert_eq!(brought_in(Some(&unreported), "c", mac), None);
    assert_eq!(brought_in(Some(&unreported), "a", mac), None);

    let declared = planned.declared().await;
    let held = observed(Some(planned.record(&declared)));
    let linked = Linked::default();
    let plan = Plan::new(&declared, &held, &undriven(), &unprovided(), &linked);
    let mut plan = plan.expect("a plan");
    let host = plan
        .hosts
        .iter_mut()
        .find(|planned| planned.host == name("b"));
    let host = host.expect("the host");
    assert_eq!(plan::line(host).mark, render::Mark::Unchanged);
    host.brought_in = true;
    assert_eq!(plan::line(host).mark, render::Mark::New);
    assert!(plan.changes());
}

// A machine its driver plans to create is new, with its system, and boots an image; one it
// updates is a change of the host beside its system, the change's differences below; one of a
// host removed from the locket's file is deleted, after the hosts, and asked for. A provider's
// plan is a section of its own, a line per change and its notes, counted beside the hosts. Against
// a log that did not answer, the heading says every host is new. A machine its driver could not
// read is skipped, with why, and its host's system declared.
#[tokio::test]
async fn machine_changes_print_beside_their_hosts_and_a_provider_in_its_own_section() {
    let planned = Planned::new(&[
        ("a", ""),
        ("web", "machine = { cloud = { size = \"small\" } }"),
        ("db", "machine = { cloud = { size = \"large\" } }"),
        ("far", "machine = { cloud = { size = \"small\" } }"),
    ]);
    planned.fake.set("web", Declares::new("web 1", &[]));
    planned.fake.set("db", Declares::new("db 1", &[]));
    let declared = planned.declared().await;
    let record = planned.record(&declared);
    let cloud = Cloud {
        away: BTreeSet::from([name("far")]),
        ..Cloud::default()
    };
    let made = [("db", "small"), ("old", "small")];
    *cloud.made.lock().expect("the machines") = made
        .map(|(host, size)| (name(host), size.to_owned()))
        .into();
    let accounts = Accounts {
        plan: provider::Plan {
            changes: vec![provider::Change {
                action: Action::Create,
                object: String::from("dns/example.com/A/web"),
                differences: Vec::new(),
            }],
            satisfies: BTreeSet::new(),
            unmet: BTreeMap::new(),
            notes: vec![String::from("zone `example.com` is held by this account")],
            unchanged: 2,
            refused: vec![provider::Refused {
                object: String::from("dns/example.com/TXT/web"),
                reason: provider::Reason::Foreign {
                    owner: String::from("other"),
                },
            }],
        },
        ..Accounts::default()
    };
    let linked = Linked {
        providers: vec![&accounts],
        drivers: vec![&Existing, &cloud],
        unlinked: Vec::new(),
    };
    plan::made(&declared, &linked).expect("each kind's driver");
    let driven = machines::plan(&linked.drivers, &declared.required).await;
    let provided = provide::plan(&linked.providers, &declared.required).await;
    let mut observed = observed(Some(record));
    let plan = Plan::new(&declared, &observed, &driven, &provided, &linked).expect("a plan");
    assert_eq!(plan.deletions(), [name("old")]);
    let skipped = plan
        .hosts
        .iter()
        .filter(|planned| planned.skipped.is_some());
    assert_eq!(
        skipped.map(|planned| &planned.host).collect::<Vec<_>>(),
        [&name("far")]
    );
    let mut rendered = render::plain(&plan.render(&provided, &Layout::default()));
    observed.log = None;
    let unanswered = Plan::new(&declared, &observed, &driven, &provided, &linked);
    let unanswered = unanswered
        .expect("a plan")
        .render(&provided, &Layout::default());
    let heading = render::plain(&unanswered).lines().next().map(str::to_owned);
    rendered.push_str(&heading.expect("a heading"));
    expect![[r#"
        machines  test · 2026-11-18T09:00:00Z
          = a    26.11 (…)
          ~ db   26.11 (…)
                 update `cloud/db` · size: small -> large
          = far  26.11 (…)
                 machine skipped: `far` is unavailable: timed out
          + web  new machine (…)
          - old  delete `cloud/old` · deletes its disks

        accounts
          + dns/example.com/A/web
          ✗ dns/example.com/TXT/web  held by locket `other`
          · note: zone `example.com` is held by this account

          1 host new · 1 host changes · 1 host removed · 2 hosts unchanged · 1 resource new · 2 resources unchanged
        machines  test · no store host answered within 30s · every host is new"#]]
    .assert_eq(&masked(&rendered));

    let image = provider::Image {
        path: planned.dir.path().join("web.raw"),
        system: PLATFORM,
        esp: 0..1,
    };
    let layout = Layout::default();
    let live = Live::new(&layout);
    let table = layout.table(std::iter::empty());
    for (driver, host, change) in driven.changes() {
        let image = (*host == name("web")).then(|| image.clone());
        let applied = machines::apply(
            driver,
            &declared.required,
            host,
            change,
            image,
            &planned.locket,
            &planned.root,
            &live,
            table,
        );
        let line = applied.await.expect("the change is made");
        assert_eq!(line.mark, render::Mark::Done);
    }
    let again = machines::plan(&linked.drivers, &declared.required).await;
    assert_eq!(again.changes().count(), 0);
}

// A run reads the consoles of the machines it created, updated or replaced, and of no other.
#[tokio::test]
async fn a_run_reads_the_consoles_of_the_machines_it_changed_alone() {
    let planned = Planned::new(&[
        ("a", ""),
        ("web", "machine = { cloud = { size = \"small\" } }"),
        ("db", "machine = { cloud = { size = \"large\" } }"),
    ]);
    let declared = planned.declared().await;
    let cloud = Cloud::default();
    let made = [("db", "large"), ("old", "small")];
    *cloud.made.lock().expect("the machines") = made
        .map(|(host, size)| (name(host), size.to_owned()))
        .into();
    let drivers: [&dyn Driver; 2] = [&Existing, &cloud];
    let driven = machines::plan(&drivers, &declared.required).await;
    let changed = driven.changed(&declared.required);
    let hosts = ["a", "web", "db", "old"].map(name);
    let consoles = changed.consoles(&hosts).await;
    let consoles: Vec<(Name, String)> = (consoles.into_iter())
        .map(|(host, console)| (host, console.expect("the console")))
        .collect();
    assert_eq!(consoles, [(name("web"), String::from("web booted\n"))]);
}

// What `diff` notes of the locket's files: a user missing a secret `locket.secrets` names, a
// module's secret no service and no user of a host reads, and an entry nothing names. A user's
// own secret that `locket.secrets` names is read.
#[tokio::test]
async fn a_missing_and_an_unread_secret_and_an_unnamed_entry_are_noted() {
    let dir = tempfile::tempdir().expect("a directory");
    let root = Seed::<Root>::generate();
    for secret in [
        "modules/shell/zsh/secrets/api-token.secret",
        "users/dyl/secrets/git-token.secret",
    ] {
        let secret: declaration::Secret = secret.parse().expect("a secret");
        secret
            .write(&root, dir.path(), b"sealed")
            .expect("the secret");
    }
    for part in ["modules/shell/zsh", "users/dyl"] {
        fs_err::write(dir.path().join(part).join("default.nix"), "{ }").expect("a part");
    }
    fs_err::create_dir_all(dir.path().join("users/eve")).expect("a user");
    fs_err::write(dir.path().join("users/eve/.keep"), "").expect("a file");
    let locket = locket(
        dir.path(),
        &root,
        &[("a", "modules = [\"shell\"]\nusers = [\"dyl\"]")],
        &["a"],
    );
    let socket = tempfile::tempdir().expect("a directory");
    let store = Store::serve(&socket.path().join("nix.sock"));
    let fake = Fake::new(store, &[("a", Declares::new("a 1", &["builder"]))]);
    let mut declared = evaluate::evaluate(&locket, &root, &fake)
        .await
        .expect("evaluated");
    let configuration = &mut declared.hosts.get_mut(&name("a")).expect("a").configuration;
    configuration.users = vec!["dyl".parse().expect("a user")];
    configuration.user_secrets = ["git-token", "netrc"].map(String::from).into();
    let notes = evaluate::notes(&locket, &declared.hosts).expect("the notes");
    expect![[r#"
        user `dyl` of host `a` has no secret `netrc`, which `locket.secrets` names; seal `users/dyl/secrets/netrc.secret`
        secret `modules/shell/zsh/secrets/api-token.secret` is read by no host of locket `test`
        nothing names `users/eve`"#]]
    .assert_eq(&notes.join("\n"));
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
    let refused = plan::made(&declared, &linked);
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
    let observed = observed(None);
    let refused = Plan::new(&declared, &observed, &undriven(), &unprovided(), &linked).map(|_| ());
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

// A host's ports no provider satisfies are refused, unless its driver's plan satisfies them.
#[tokio::test]
async fn ports_no_provider_satisfies_are_met_by_the_hosts_driver() {
    let planned = Planned::new(&[("a", "")]);
    let mut requires = Declares::new("a 1", &["builder"]);
    requires.requirements.ports.udp.push(23566..=23566);
    planned.fake.set("a", requires);
    let declared = planned.declared().await;
    let observed = observed(None);
    let linked = Linked::default();
    let ports = provider::Requirement::Ports { host: name("a") };
    let refused = Plan::new(&declared, &observed, &undriven(), &unprovided(), &linked);
    let Err(Refusal::Unmet { requirements, .. }) = refused else {
        panic!("ports no provider satisfies are refused: {refused:?}");
    };
    let unmet: Vec<_> = requirements
        .iter()
        .map(|unmet| &unmet.requirement)
        .collect();
    assert_eq!(unmet, [&ports]);
    let machines = Machines {
        satisfies: BTreeSet::from([ports]),
        ..Machines::default()
    };
    let driven = Driven {
        plans: vec![(&Existing, Ok(machines))],
    };
    Plan::new(&declared, &observed, &driven, &unprovided(), &linked).expect("a plan");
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
    let observed = observed(Some(record));
    let refused = Plan::new(
        &moved,
        &observed,
        &undriven(),
        &unprovided(),
        &Linked::default(),
    )
    .map(|_| ());
    assert!(
        matches!(
            refused,
            Err(Refusal::Declaration(control::Error::Unreplicated { .. }))
        ),
        "{refused:?}"
    );

    let mut relayed = declared;
    relayed.relay = Some("https://relay.example.com".parse().expect("a relay"));
    let refused = Plan::new(
        &relayed,
        &observed,
        &undriven(),
        &unprovided(),
        &Linked::default(),
    )
    .map(|_| ());
    assert!(matches!(refused, Err(Refusal::Relay { .. })), "{refused:?}");
}

// A host whose platform no host runs the unit `builder` on is refused before anything changes,
// naming the platform: the base image's builder of a host the locket does not name a builder
// takes no job.
#[tokio::test]
async fn a_host_of_a_platform_without_a_builder_is_refused() {
    let planned = Planned::new(&[("a", ""), ("b", "")]);
    planned.fake.set("a", Declares::new("a 1", &[]));
    let declared = planned.declared().await;
    let refused = Plan::new(
        &declared,
        &observed(None),
        &undriven(),
        &unprovided(),
        &Linked::default(),
    )
    .map(|_| ());
    assert!(
        matches!(
            &refused,
            Err(Refusal::Declaration(control::Error::Unbuildable { host, platform: PLATFORM }))
                if *host == name("a")
        ),
        "{refused:?}"
    );
}

// `deploy` asks once before a plan that changes something, naming the hosts it reboots and the
// machines it deletes; `--yes` consents to the plan as printed, and nothing changing asks nothing.
#[test]
fn deploy_asks_once_unless_given_yes() {
    let hosts = |hosts: &[&str]| -> Vec<Name> { hosts.iter().map(|host| name(host)).collect() };
    let ask = |yes, changes, reboots: &[&str], deletes: &[&str]| {
        crate::question(yes, changes, &hosts(reboots), &hosts(deletes))
    };
    assert_eq!(ask(false, false, &[], &[]), None);
    assert_eq!(ask(true, true, &["a", "b"], &["c"]), None);
    let asked = [
        ask(false, true, &[], &[]),
        ask(false, true, &["a", "b"], &[]),
        ask(false, true, &["a"], &["c"]),
    ];
    let asked: Vec<String> = asked.into_iter().flatten().collect();
    expect![[r#"
        make these changes?
        make these changes, rebooting `a`, `b`?
        make these changes, rebooting `a`, deleting the machines of `c`?"#]]
    .assert_eq(&asked.join("\n"));
}

// With no terminal to ask at, a deploy that would ask is refused, naming the flag; a test's
// standard input is no terminal.
#[tokio::test]
async fn a_deploy_without_a_terminal_to_ask_is_refused() {
    let asked = crate::ask(String::from("make these changes?")).await;
    let error = asked.expect_err("no terminal to ask at");
    assert!(matches!(
        error.downcast_ref::<Refusal>(),
        Some(Refusal::Unasked)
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
    let mail = provider::Requirement::Name {
        host: name("mail"),
        name: "mail.example.com".parse().expect("a name"),
    };
    let refusals = [
        Refusal::Unmade {
            host: name("guest"),
            kind: String::from("hypervisor"),
            feature: Some("hypervisor"),
        },
        Refusal::Unmet {
            requirements: vec![Unmet {
                requirement: mail.clone(),
                reasons: Vec::new(),
            }],
            feature: Some("accounts"),
        },
        Refusal::Unmet {
            requirements: vec![Unmet {
                requirement: mail,
                reasons: vec![("accounts", Arc::new(io::Error::other("no zone holds it")))],
            }],
            feature: None,
        },
        Refusal::Relay {
            declared: Some("https://relay.example.com".parse().expect("a relay")),
            held: None,
        },
        Refusal::Superseded,
        Refusal::Unread,
        Refusal::Unasked,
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
        no provider satisfies name `mail.example.com` of `mail` (accounts: no zone holds it)
        relay `https://relay.example.com/` differs from n0's, which the log's declaration states; moving the relay is not built
        superseded by another deploy
        help: run `locket diff` again
        the log holds a `Declaration` the plan did not read
        help: run `locket deploy` again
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
        payload: Status::new(system.clone(), result),
    };
    let build = record.payload.build(id).expect("the build of `a`").clone();
    fn at<T>(offset: u64, time: jiff::Timestamp, author: EndpointId, payload: T) -> Record<T> {
        let offset = Offset::from(offset);
        Record {
            offset,
            time,
            author,
            payload,
        }
    }
    let (time, author) = (record.time, EndpointId::from(id));
    let mut jobs = Jobs::default();
    let submitted = Job::Submitted {
        platform: build.platform,
        targets: vec![build.target()],
    };
    jobs.insert(at(1, time, author, submitted));
    let mut runs = Runs::default();
    let run = |state| Run {
        job: Offset::from(1),
        state,
    };
    runs.insert(at(2, time, author, run(State::Taken)));
    let finished = State::Finished {
        log: iroh_blobs::Hash::EMPTY,
        result: Ok(vec![build.closure]),
    };
    runs.insert(at(3, time, author, run(finished)));
    let mut lines = Vec::new();
    for status in [
        None,
        Some(status(Ok(()))),
        Some(status(Err(String::from("activation failed")))),
    ] {
        let mut statuses = Statuses::default();
        let built = match status {
            Some(status) => {
                statuses.insert(status);
                (jobs.clone(), runs.clone())
            }
            None => (Jobs::default(), Runs::default()),
        };
        let folds = Folds::of(Some(record.clone()), built.0, built.1, statuses);
        let line = follow::line(&name("a"), id, &folds.borrow(), &Layout::default());
        let line = render::plain(&Layout::default().table([&line.name]).line(&line));
        lines.push(String::from(line.trim_start()));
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
