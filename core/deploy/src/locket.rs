//! `deploy`'s stages against hosts in one process ([`daemon::test_utils::Locket`]): a locket's
//! files, evaluated by a fake whose systems are the test platform's, planned, published, built
//! by the builder unit of `a`, the store host, and switched to, each host followed through its
//! records.

use std::collections::BTreeMap;
use std::future::{pending, ready};
use std::time::Duration;

use control::{Change, Folds, Progresses};
use daemon::test_utils::{Composed, Locket as Hosts, Running};
use declaration::Locket;
use provider::{Driver, Existing};

use crate::plan::Against;
use crate::render::{self, Layout};
use crate::tests::{Accounts, Declares, Fake, PLATFORM, locket, name};
use crate::{
    Changed, Consent, Deploy, Exit, Linked, Reach, Refusal, Verb, follow, publish, status,
};

/// What deploys without the question, reboots included.
const YES: Verb = Verb::Deploy(Consent {
    changes: true,
    reboots: true,
    deletes: true,
});

/// A locket of hosts in one process, `a` its store host running the builder unit: its files,
/// its evaluation, and the operator's reach.
struct Fixture {
    hosts: Hosts,
    _dir: tempfile::TempDir,
    locket: Locket,
    fake: Fake,
    reach: Reach,
    linked: Linked<'static>,
    _builder: Running,
}

/// Returns the system text of `host`, as the in-process hosts read it, with `units` opened.
fn text(hosts: &Hosts, host: &str, units: &[&str]) -> String {
    let composed = Composed {
        host: host.to_owned(),
        config: hosts.config(&["a"], units),
    };
    toml::to_string(&composed).expect("a composed system")
}

impl Fixture {
    /// Returns the locket of `names`, each booted on its first system and serving, `a` first.
    async fn new(names: &[&str]) -> Fixture {
        let platforms: Vec<(&str, nix::Platform)> =
            names.iter().map(|host| (*host, PLATFORM)).collect();
        let hosts = Hosts::new(&platforms).await;
        let units = |host: &str| -> &'static [&'static str] {
            if host == "a" { &["builder"] } else { &[] }
        };
        for host in names {
            hosts.boot(host, hosts.config(&["a"], units(host)));
        }
        hosts.start().await;
        let builder = hosts.hosts["a"].builder();
        let dir = tempfile::tempdir().expect("a directory");
        let tables: Vec<(&str, &str)> = names.iter().map(|host| (*host, "")).collect();
        let locket = locket(dir.path(), hosts.root(), &tables, &["a"]);
        let declares: Vec<(&str, Declares)> = (names.iter())
            .map(|host| {
                (
                    *host,
                    Declares::new(text(&hosts, host, units(host)), units(host)),
                )
            })
            .collect();
        let fake = Fake::new(hosts.store().clone(), &declares);
        let seed = hosts.root().child(&name(Hosts::NAME));
        let operator = control::admission::operator(&seed, None).loopback(hosts.network());
        let reach = Reach::bind(operator, seed.id(), [hosts.hosts["a"].id]).await;
        Fixture {
            reach: reach.expect("the operator binds"),
            hosts,
            _dir: dir,
            locket,
            fake,
            linked: Linked {
                drivers: vec![&Existing],
                ..Linked::default()
            },
            _builder: builder,
        }
    }

    fn deploy(&self) -> Deploy<'_> {
        Deploy {
            locket: &self.locket,
            root: self.hosts.root(),
            evaluate: &self.fake,
            linked: &self.linked,
            nix: self.hosts.store().socket().to_owned(),
        }
    }

    /// Has `host` declare a system that differs from its present one and runs as it does.
    fn change(&self, host: &str, units: &[&str]) {
        let text = text(&self.hosts, host, units) + "# changed\n";
        self.fake.set(host, Declares::new(text, units));
    }

    /// Returns each host's change, as `diff` plans it.
    async fn diff(&self) -> Vec<(String, Change)> {
        let planned = self.deploy().plan(&self.reach).await.expect("a plan");
        let hosts = planned.plan.hosts.iter();
        hosts
            .map(|host| (host.host.to_string(), host.change))
            .collect()
    }

    /// Returns the system each host runs.
    fn running(&self) -> BTreeMap<String, nix::System> {
        let running = self
            .hosts
            .hosts
            .iter()
            .map(|(host, node)| (host.clone(), node.running()));
        running.collect()
    }
}

// Against an empty log every host plans new. `deploy` appends one `Declaration` and the job that
// builds its systems, serves their closures until `a` holds them, and follows each host until it
// runs its system: the builder unit of `a` builds each, and each host installs and switches.
// `status` then shows every host running, `a` with its roles, and `diff` plans no change; a deploy
// of it submits no job, each build being one a run built. A deploy with `b` changed changes `b`
// alone.
#[tokio::test(flavor = "multi_thread")]
async fn converge() {
    let fixture = Fixture::new(&["a", "b", "c"]).await;
    let unchanged = |hosts: &[&str]| -> Vec<(String, Change)> {
        (hosts.iter())
            .map(|host| ((*host).to_owned(), Change::Unchanged))
            .collect()
    };
    let diff = fixture.diff().await;
    assert!(
        diff.iter().all(|(_, change)| *change == Change::New),
        "{diff:?}"
    );

    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Converged);
    fixture.hosts.converged().await;

    let log = fixture.reach.log();
    let folds = Folds::fold(log).await.expect("the folds");
    let progresses = log.fold(Progresses::insert).await.expect("the progresses");
    let shown = (jiff::Timestamp::now(), false);
    let table = status::table(
        &folds.borrow(),
        &progresses.borrow(),
        Some(&fixture.locket),
        "a",
        shown,
    );
    let rows: Vec<String> = table.iter().map(|row| render::plain(row)).collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|row| row.contains('✓')), "{rows:?}");
    assert!(
        rows[0].starts_with('>') && rows[0].contains("store, builder"),
        "{rows:?}"
    );
    assert_eq!(fixture.diff().await, unchanged(&["a", "b", "c"]));
    let jobs = fixture.hosts.records::<control::job::Job>().await.len();
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Converged);
    assert_eq!(
        fixture.hosts.records::<control::job::Job>().await.len(),
        jobs
    );

    let before = fixture.running();
    fixture.change("b", &[]);
    let mut changed = unchanged(&["a", "b", "c"]);
    changed[1].1 = Change::Changes;
    assert_eq!(fixture.diff().await, changed);
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Converged);
    let after = fixture.running();
    assert_ne!(before["b"], after["b"]);
    assert_eq!((&before["a"], &before["c"]), (&after["a"], &after["c"]));
}

// A system that fails to build fails the deploy, which exits 1, and its host keeps the system it
// ran. The repaired declaration converges.
#[tokio::test(flavor = "multi_thread")]
async fn failed_build() {
    let fixture = Fixture::new(&["a", "b"]).await;
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Converged);
    let ran = fixture.hosts.hosts["b"].running();

    let mut failing = Declares::new("", &[]);
    failing.built = Err(String::from("error: builder for 'b' failed"));
    fixture.fake.set("b", failing);
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    assert_eq!(fixture.hosts.hosts["b"].running(), ran);

    fixture.change("b", &[]);
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Converged);
}

// A system that fails to switch fails the deploy, which exits 1, and its host keeps the system it
// ran; the other hosts converge.
#[tokio::test(flavor = "multi_thread")]
async fn failed_switch() {
    let fixture = Fixture::new(&["a", "broken"]).await;
    let ran = fixture.hosts.hosts["broken"].running();
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    assert_eq!(fixture.hosts.hosts["broken"].running(), ran);
    let a = fixture.fake.derivation("a");
    assert_eq!(fixture.hosts.hosts["a"].running(), nix::System::from(&a));
}

// A provider whose plan refuses an object fails `diff`, and `deploy` changes nothing: no
// provider's change is made and no host's system.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_object_fails_diff_and_deploy_changes_nothing() {
    let fixture = Fixture::new(&["a", "b"]).await;
    let accounts = Accounts {
        plan: provider::Plan {
            changes: vec![provider::Change {
                action: provider::Action::Create,
                object: String::from("dns/example.com/A/b"),
                differences: Vec::new(),
            }],
            refused: vec![provider::Refused {
                object: String::from("dns/example.com/TXT/b"),
                reason: provider::Reason::Foreign {
                    owner: String::from("other"),
                },
            }],
            ..provider::Plan::default()
        },
        ..Accounts::default()
    };
    let linked = Linked {
        providers: vec![&accounts],
        drivers: vec![&Existing],
        unlinked: Vec::new(),
    };
    let deploy = Deploy {
        linked: &linked,
        ..fixture.deploy()
    };
    let diff = deploy.run(&fixture.reach, Verb::Diff).await;
    assert_eq!(diff.expect("the diff runs"), Exit::Failed);
    let ran = fixture.running();
    let exit = deploy.run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    assert!(accounts.applied.lock().expect("the changes").is_empty());
    assert!(
        fixture
            .hosts
            .records::<control::job::Job>()
            .await
            .is_empty()
    );
    assert_eq!(fixture.running(), ran);
}

// A store host fetches a published closure from the operator, whose endpoint admits it to the
// blob protocol.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_host_fetches_a_published_closure_from_the_operator() {
    let fixture = Fixture::new(&["a", "b"]).await;
    let unchanged = Changed::default();
    let planned = fixture.deploy().plan(&fixture.reach).await.expect("a plan");
    let mut daemon = nix::Daemon::connect(fixture.hosts.store().socket())
        .await
        .expect("the operator's store");
    let published = publish::publish(
        &fixture.reach,
        &planned.declared,
        &planned.plan,
        &mut daemon,
        &unchanged,
    );
    let published = published.await.expect("the declaration is published");
    let a = fixture.hosts.hosts["a"].id.into();
    for build in published.declaration.builds().values() {
        let held = fixture
            .reach
            .blobs()
            .await_completion(build.closure.content(), a);
        let held = tokio::time::timeout(Duration::from_secs(10), held).await;
        held.expect("`a` holds the closure").expect("observed");
    }
    fixture.hosts.converged().await;
}

// A store host that does not answer fails the publish at once, unless the run changed its
// machine: then the publish waits while `a` is stopped and returns once `a` serves again.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_store_host_is_waited_for() {
    let fixture = Fixture::new(&["a", "b"]).await;
    let unchanged = Changed::default();
    let deploy = fixture.deploy();
    let planned = deploy.plan(&fixture.reach).await.expect("a plan");
    let mut daemon = nix::Daemon::connect(fixture.hosts.store().socket())
        .await
        .expect("the operator's store");
    let a = &fixture.hosts.hosts["a"];
    a.stop().await;
    let published = publish::publish(
        &fixture.reach,
        &planned.declared,
        &planned.plan,
        &mut daemon,
        &unchanged,
    );
    published.await.expect_err("no store host answers");
    let required = &planned.declared.required;
    let changed: Changed<'_> = [(&Existing as &dyn Driver, &required.hosts[&a.name])]
        .into_iter()
        .collect();
    let published = publish::publish(
        &fixture.reach,
        &planned.declared,
        &planned.plan,
        &mut daemon,
        &changed,
    );
    tokio::pin!(published);
    let waiting = Duration::from_millis(300);
    tokio::time::timeout(waiting, &mut published)
        .await
        .expect_err("the publish waits while `a` is stopped");
    a.start().await;
    published
        .await
        .expect("the declaration is published once `a` answers");
    fixture.hosts.converged().await;
}

// Each host's state directory emptied of all but the log and the blob store, with its process
// stopped: each keeps the system it ran, and the next plan changes nothing, all of it derived
// from the log.
#[tokio::test(flavor = "multi_thread")]
async fn wiped_state() {
    let fixture = Fixture::new(&["a", "b"]).await;
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Converged);
    let ran = fixture.running();
    for node in fixture.hosts.hosts.values() {
        node.stop().await;
        let state = node.dir.join("state");
        for entry in fs_err::read_dir(&state).expect("the state directory") {
            let path = entry.expect("an entry").path();
            let kept = ["log", "blobs"].map(std::ffi::OsStr::new);
            if kept.contains(&path.file_name().expect("a name")) {
                continue;
            }
            match path.is_dir() {
                true => fs_err::remove_dir_all(&path),
                false => fs_err::remove_file(&path),
            }
            .expect("the entry removed");
        }
        node.start().await;
    }
    assert_eq!(fixture.running(), ran);
    let diff = fixture.diff().await;
    assert!(
        diff.iter().all(|(_, change)| *change == Change::Unchanged),
        "{diff:?}"
    );
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Converged);
}

// An interrupt while `deploy` follows the hosts ends it with 130, and the hosts converge after.
#[tokio::test(flavor = "multi_thread")]
async fn interruption() {
    let fixture = Fixture::new(&["a", "b"]).await;
    let unchanged = Changed::default();
    let planned = fixture.deploy().plan(&fixture.reach).await.expect("a plan");
    let mut daemon = nix::Daemon::connect(fixture.hosts.store().socket())
        .await
        .expect("the operator's store");
    let published = publish::publish(
        &fixture.reach,
        &planned.declared,
        &planned.plan,
        &mut daemon,
        &unchanged,
    );
    let published = published.await.expect("the declaration is published");
    let layout = Layout::default();
    let followed = follow::follow(&fixture.reach, &published, &unchanged, &layout, ready(()));
    let followed = followed.await.expect("the hosts are followed");
    assert_eq!(followed.exit, Exit::Interrupted);
    fixture.hosts.converged().await;
}

// Two runs that plan against one `Declaration`: the first to publish appends its own, and the
// second is refused as superseded. A run that planned against no answer from the log is refused
// once the log holds a `Declaration` it did not read.
#[tokio::test(flavor = "multi_thread")]
async fn a_concurrent_deploy_is_superseded() {
    let fixture = Fixture::new(&["a", "b"]).await;
    let unchanged = Changed::default();
    let exit = fixture.deploy().run(&fixture.reach, YES).await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Converged);
    fixture.change("b", &[]);
    let deploy = fixture.deploy();
    let first = deploy.plan(&fixture.reach).await.expect("a plan");
    let mut second = deploy.plan(&fixture.reach).await.expect("a plan");
    let mut daemon = nix::Daemon::connect(fixture.hosts.store().socket())
        .await
        .expect("the operator's store");
    let reach = &fixture.reach;
    let published = publish::publish(reach, &first.declared, &first.plan, &mut daemon, &unchanged);
    let published = published.await.expect("the first publishes");
    let layout = Layout::default();
    let followed = follow::follow(reach, &published, &unchanged, &layout, pending::<()>());
    assert_eq!(followed.await.expect("followed").exit, Exit::Converged);

    let refused = publish::publish(
        reach,
        &second.declared,
        &second.plan,
        &mut daemon,
        &unchanged,
    );
    let refused = refused.await.expect_err("the second is superseded");
    assert!(
        matches!(refused.downcast_ref(), Some(Refusal::Superseded)),
        "{refused:?}"
    );
    second.plan.against = Against::Nothing;
    let refused = publish::publish(
        reach,
        &second.declared,
        &second.plan,
        &mut daemon,
        &unchanged,
    );
    let refused = refused.await.expect_err("an unread declaration refuses");
    assert!(
        matches!(refused.downcast_ref(), Some(Refusal::Unread)),
        "{refused:?}"
    );
}
