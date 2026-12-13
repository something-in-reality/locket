//! The command: `deploy` computes the declaration, shows the plan, changes nothing before the
//! operator consents, and follows every host until it runs the declaration; `status` reads the
//! hosts from the log.

use std::assert_matches;
use std::time::Duration;

use http::Method;
use manifest::Bucket;
use schema::declaration::Signed;
use schema::kernel::{Declare, Status};
use schema::log::Record;
use schema::native;
use schema::nix::Switch;
use schema::test::{CLOUD, GUEST, LAPTOP};
use schema::{Event as _, Name, Placement};
use serde_json::json;
use tests::{Exit, LOCKET, Op, Refusal, Sim, Verb, each_seed, expect};

/// The canonical locket's hosts, as `LOCKET` lists them.
const HOSTS: [Name; 3] = [LAPTOP, GUEST, CLOUD];

/// The ten minutes from the design: a deploy that sees no progress for this long ends
/// unfinished.
const TEN_MINUTES: Duration = Duration::from_secs(600);

/// The file of the canonical project `acme`, `accounts/google-cloud/acme.toml`, which configures
/// where the project creates a host's buckets.
const BUCKETS: &str = "[buckets]\nlocation = \"australia-southeast1\"\n";

/// The canonical locket with the relay `relay.example.org`, which issues the tokens that bucket
/// access is federated from.
const RELAYED: &str = r#"
[locket]
name = "test"
relay = "relay.example.org"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
machine = { google-cloud = { account = "acme", zone = "australia-southeast1-b", machine-type = "c4a-standard-1" } }
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// The canonical locket with its edge, `cloud`, on a machine that a person provides.
const BROUGHT: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// The canonical locket with a second app, `mirror`, at the hostname of `site`.
const TWICE: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]

[apps.mirror]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// A locket of a Mac, `laptop`, and its guest, `vm`, which the Mac's hypervisor creates.
const GUESTED: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.vm]
platform = "aarch64-linux"
machine = { hypervisor = { host = "laptop", memory = "4GiB", disk = "20GiB" } }
roles = ["log", "object", "builder"]
modules = ["base"]
users = []
"#;

/// Returns `locket deploy`, with `--yes` if `yes` is true.
fn deploy(yes: bool) -> Verb {
    Verb::Deploy { locket: None, yes }
}

/// Returns the kernel of `host`.
fn kernel(host: Name) -> Placement {
    Placement {
        component: Name::from_static(native::KERNEL),
        host,
    }
}

/// The state outside the locket that a deploy changes: each vendor's writes, each declaration in
/// the log, and the operations on each host's machine.
type Outside = ([Vec<(Method, String)>; 3], Vec<Record>, [Vec<Op>; 3]);

/// Returns what is outside the locket of `sim`.
async fn outside(sim: &Sim) -> Outside {
    let writes = [
        sim.cloudflare().writes(),
        sim.github().writes(),
        sim.google().writes(),
    ];
    let ops = HOSTS.map(|host| sim.host(&host).machine().ops());
    (writes, sim.records(&Signed::TOPIC).await, ops)
}

#[test]
fn nothing_outside_the_locket_changes_before_consent() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let started = outside(&sim).await;
        sim.nix().change(&GUEST);
        let diff = sim.run(Verb::Diff { locket: None }).await;
        assert_matches!(diff.exit, Ok(Exit::Converged));
        assert_eq!(outside(&sim).await, started);
    });
}

#[test]
fn a_refusal_changes_nothing() {
    each_seed(async || {
        let sim = Sim::builder(TWICE).undeclared().start().await;
        let ops = HOSTS.map(|host| sim.host(&host).machine().ops());
        let shown = sim.run(deploy(true)).await;
        assert_matches!(
            shown.exit,
            Err(Refusal::Manifest(manifest::Error::ServedTwice(_)))
        );
        let writes = [
            sim.cloudflare().writes(),
            sim.github().writes(),
            sim.google().writes(),
        ];
        assert_eq!(writes, [Vec::new(), Vec::new(), Vec::new()]);
        assert_eq!(HOSTS.map(|host| sim.host(&host).machine().ops()), ops);
        let kept = HOSTS.map(|host| sim.host(&host).declaration());
        assert_eq!(kept, [None, None, None]);
    });
}

#[test]
fn a_deploy_without_a_terminal_needs_yes() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET).undeclared().start().await;
        let shown = sim.run(deploy(false)).await;
        assert_matches!(shown.exit, Err(Refusal::Unasked));
    });
}

#[test]
fn a_deploy_the_person_declines_changes_nothing() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let started = outside(&sim).await;
        sim.nix().change(&GUEST);
        sim.type_line("n");
        let shown = sim.run(deploy(false)).await;
        assert_matches!(shown.exit, Err(Refusal::Cancelled));
        assert_eq!(outside(&sim).await, started);
    });
}

#[test]
fn the_first_declaration_is_serial_one() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET).undeclared().start().await;
        sim.deploy().await;
        assert_eq!(sim.declaration().serial, 1);
    });
}

#[test]
fn an_unchanged_declaration_is_not_signed_again() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let signed = sim.records(&Signed::TOPIC).await;
        sim.deploy().await;
        assert_eq!(sim.records(&Signed::TOPIC).await, signed);
    });
}

#[test]
fn a_first_deploy_hands_each_host_the_declaration() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET).undeclared().start().await;
        sim.deploy().await;
        for host in HOSTS {
            let kept = sim.host(&host).declaration().map(|kept| kept.serial);
            assert_eq!(kept, Some(1));
        }
    });
}

#[test]
fn a_missed_first_hand_is_recovered() {
    each_seed(async || {
        let logs = LOCKET.replace(r#"roles = ["builder"]"#, r#"roles = ["builder", "log"]"#);
        let sim = Sim::builder(&logs).undeclared().start().await;
        for host in [LAPTOP, GUEST] {
            sim.host(&host).stop().await;
        }
        let first = sim.run(deploy(true)).await;
        assert_matches!(
            first.exit,
            Ok(Exit::Failed | Exit::Unfinished) | Err(Refusal::Unreachable(_))
        );
        let kept = |host: &Name| sim.host(host).declaration().map(|kept| kept.serial);
        assert_eq!(kept(&CLOUD), Some(1));
        for host in [LAPTOP, GUEST] {
            sim.host(&host).start().await;
            assert_eq!(kept(&host), None);
        }
        sim.deploy().await;
        for host in HOSTS {
            assert_eq!(kept(&host), Some(1));
        }
        assert_eq!(sim.records(&Signed::TOPIC).await.len(), 1);
    });
}

#[test]
fn a_failed_build_fails_the_deploy_and_switches_no_host() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let ops = HOSTS.map(|host| sim.host(&host).machine().ops());
        let new = sim.nix().change(&GUEST);
        sim.nix().fail(&new.derivation.path);
        let deployed = sim.run(deploy(true)).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        assert_eq!(HOSTS.map(|host| sim.host(&host).machine().ops()), ops);
    });
}

#[test]
fn a_deploy_nothing_moves_for_ten_minutes_is_unfinished() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        sim.nix().change(&GUEST);
        sim.nix().hold();
        let started = tokio::time::Instant::now();
        let deployed = sim.run(deploy(true)).await;
        assert_matches!(deployed.exit, Ok(Exit::Unfinished));
        assert!(started.elapsed() >= TEN_MINUTES);
    });
}

#[test]
fn one_deploy_runs_at_a_time_on_a_machine() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET).undeclared().start().await;
        let (first, second) = tokio::join!(sim.run(deploy(true)), sim.run(deploy(true)));
        assert_matches!(
            (first.exit, second.exit),
            (Ok(Exit::Converged), Err(Refusal::Locked(_)))
                | (Err(Refusal::Locked(_)), Ok(Exit::Converged))
        );
    });
}

#[test]
fn a_deploy_after_another_published_is_superseded() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let serial = sim.declaration().serial;
        let guest = sim.host(&GUEST);
        guest.stop().await;
        sim.nix().change(&CLOUD);
        let another = async {
            sim.until(async || (sim.declaration().serial > serial).then_some(()))
                .await;
            let another = sim.unstated(|declaration| declaration.serial += 1);
            let declarations = sim.operator().log().topic::<Signed>();
            declarations.publish(&another).await.expect("published");
            sim.partition(&GUEST, &CLOUD);
            guest.start().await;
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy(true)), another);
        sim.heal(&GUEST, &CLOUD);
        assert_matches!(deployed.exit, Err(Refusal::Superseded));
    });
}

#[test]
fn the_command_learns_from_the_hosts_a_declaration_handed_to_them_alone() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let running = sim.declaration().serial + 1;
        let handed = sim.unstated(|declaration| declaration.serial = running);
        for host in HOSTS {
            let hand = Declare {
                signed: handed.clone(),
            };
            let taken = sim.operator().call(&kernel(host), hand).await;
            assert_matches!(taken, Ok(_));
        }
        sim.nix().change(&GUEST);
        sim.deploy().await;
        assert_eq!(sim.declaration().serial, running + 1);
    });
}

#[test]
fn the_plan_shows_every_grant_and_each_providers_changes() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET).undeclared().start().await;
        let shown = sim.run(Verb::Diff { locket: None }).await;
        assert_matches!(shown.exit, Ok(Exit::Converged));
        expect![[r#"
            + host cloud: aarch64-linux on google-cloud acme { machine-type = "c4a-standard-1", zone = "australia-southeast1-b" }
            + host guest: aarch64-linux
            + host laptop: aarch64-darwin
            + component hypervisor: on laptop
            + component kernel: on cloud, guest, laptop
            + component log: on cloud, guest, laptop
            + component nix: on guest, laptop
            + component nix-darwin: on laptop
            + component nixos: on cloud, guest
            + component object: on cloud, guest, laptop
            + component proc: on cloud, guest, laptop
            + component reverse-proxy: on cloud
            + component secrets: on cloud, guest, laptop
            + component site: on cloud
            + component ssh: on cloud, guest, laptop
            + topic locket:build@2: kept 30 days
            + topic locket:certificate@3: kept 90 days
            + topic locket:declaration@3: kept forever
            + topic locket:diagnostic@3: kept 30 days
            + topic locket:order@2: kept 90 days
            + topic locket:status@4: compacted to the newest event per key
            + topic locket:switch@3: kept 30 days
            + grants hypervisor: filesystem /Library/Application Support/locket/guests write
            + grants nix: filesystem /nix/var/nix/gcroots write; proc nix, nix-store; topics locket:build@2 write, locket:declaration@3 read
            + grants nix-darwin: filesystem /nix/var/nix/gcroots write, /var/log/locket read; proc nix, nix-store, nix-env, readlink, launchctl; topics locket:declaration@3 read, locket:switch@3 write
            + grants nixos: filesystem /nix/store read, /nix/var/nix/gcroots write, /proc/sys/kernel/random read; proc nix, nix-store, nix-env, readlink, systemctl, systemd-run, journalctl, systemd-bless-boot; topics locket:declaration@3 read, locket:switch@3 write
            + grants reverse-proxy: state; listen 21685, 21684; loopback 21687; connect 127.0.0.1:21686; http acme.example.org; keys account-key, relay-key; topics locket:certificate@3 write, locket:declaration@3 read, locket:order@2 write
            + grants secrets: filesystem /run/secrets write
            + grants site: none
            + google-cloud acme: machine cloud aarch64-linux { zone = "australia-southeast1-b", machine-type = "c4a-standard-1" }
            + cloudflare example.org: example.org -> cloud (after its machine is created)
            + build app site: /nix/store/dpwr4m3frkjnzy0n4bmcyrd66kr74cgc-site.drv on aarch64-linux
            + build system for cloud: /nix/store/3j66va3v1jai8v16s7jh0hr3y56ryh5m-system-cloud-1.drv on aarch64-linux
            + build system for guest: /nix/store/3ld4qmacqz88jyindxdp4pz1w3smmhl6-system-guest-1.drv on aarch64-linux
            + build system for laptop: /nix/store/pc38ikzx72b0vzymvh9f7qv9nxpca5q1-system-laptop-1.drv on aarch64-darwin
            + install laptop on this Mac: build its system here and activate it with sudo
        "#]]
        .assert_eq(&shown.text);
    });
}

#[test]
fn status_shows_each_hosts_serial_and_components() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        for host in HOSTS {
            sim.ended::<Switch>(&host, 1).await;
        }
        let status = Verb::Status {
            locket: None,
            watch: false,
            long: false,
        };
        let shown = sim.run(status).await;
        assert_matches!(shown.exit, Ok(Exit::Converged));
        expect![[r#"
            HOST    VERSION  SERIAL  RUNNING  STATE
            cloud   1.0.0    1       9/9      running
            guest   1.0.0    1       8/8      running
            laptop  1.0.0    1       9/9      running
        "#]]
        .assert_eq(&shown.text);
    });
}

#[test]
fn a_mac_running_deploy_is_brought_in() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET).undeclared().start().await;
        sim.deploy().await;
        let declaration = sim.declaration();
        let system = declaration.hosts[&LAPTOP].system.clone();
        let system = system.expect("a system").path;
        let ops = [Op::Profile(system.clone()), Op::Activated(system)];
        assert_eq!(sim.host(&LAPTOP).machine().ops(), ops);
    });
}

#[test]
fn a_macs_guest_is_made_by_the_deploy_that_brings_the_mac_in() {
    each_seed(async || {
        let sim = Sim::builder(GUESTED).undeclared().start().await;
        let shown = sim.deploy().await;
        let line =
            r#"+ host vm: aarch64-linux on hypervisor laptop { disk = "20GiB", memory = "4GiB" }"#;
        assert!(
            shown.text.lines().any(|shown| shown == line),
            "{}",
            shown.text
        );
        let vm = Name::from_static("vm");
        let held = sim.host(&vm).declaration();
        assert_eq!(held.map(|declaration| declaration.serial), Some(1));
    });
}

#[test]
fn cost_notes_an_account_with_no_billing_export() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let shown = sim.run(Verb::Cost { locket: None }).await;
        assert_matches!(shown.exit, Ok(Exit::Converged));
        expect![[r#"
            google-cloud acme
              no billing export configured
              help: set it in `accounts/google-cloud/acme.toml`
        "#]]
        .assert_eq(&shown.text);
    });
}

#[test]
fn a_change_that_fails_stops_only_what_follows_from_it() {
    each_seed(async || {
        let backup = Bucket {
            vendor: Name::from_static("google-cloud"),
            account: "acme".to_owned(),
            directory: "/run/buckets/backup".to_owned(),
        };
        let sim = Sim::builder(RELAYED)
            .write("accounts/google-cloud/acme.toml", BUCKETS)
            .evaluate(&CLOUD, move |evaluation| {
                evaluation.buckets.insert("backup".to_owned(), backup);
            })
            .start()
            .await;
        for bucket in sim.google().buckets.values_mut() {
            bucket["location"] = json!("US");
        }
        sim.nix().change(&GUEST);
        let deployed = sim.run(deploy(true)).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        let declaration = sim.declaration();
        assert_eq!(declaration.serial, 2);
        for name in HOSTS {
            let host = sim.host(&name);
            let status = Status {
                addresses: host.addresses(),
                ..schema::test::status(&declaration, &name)
            };
            assert_eq!(host.status(), status);
        }
    });
}

#[test]
fn a_brought_edge_is_addressed_by_its_hand() {
    each_seed(async || {
        let sim = Sim::builder(BROUGHT).undeclared().start().await;
        sim.deploy().await;
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let address = sim.host(&CLOUD).addresses().into_iter().next();
        let address = address.expect("an address");
        let record = json!({ "id": "r1", "zone_id": "z1", "type": "A", "name": "example.org",
            "content": address.to_string(), "ttl": 1, "comment": provider::owner(&locket.id()) });
        assert_eq!(sim.cloudflare().records, [record]);
    });
}
