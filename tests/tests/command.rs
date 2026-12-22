//! The command: `deploy` computes the declaration, shows the plan, changes nothing before the
//! operator consents, and follows every host until it runs the declaration; `status` reads the
//! hosts from the database.

use std::assert_matches;
use std::time::Duration;

use http::Method;
use manifest::{Bucket, Locket, Role};
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::database::Record;
use schema::declaration::{Envelope, Item};
use schema::kernel::Status;
use schema::nix::{StorePath, Switch};
use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP};
use schema::{Event as _, Hostname, Name};
use serde_json::{Value, json};
use tests::vendors::{OWNER, PROJECT, Vendor as _};
use tests::{
    Exit, HOSTS, Op, Refusal, Sim, VM, Verb, app, deploy, diff, each_seed, expect, guested,
    installed, kernel, locket,
};

/// The twenty minutes of the design, the command's `QUIET`: a deploy in which no host changes for
/// this long ends unfinished.
const TWENTY_MINUTES: Duration = Duration::from_secs(20 * 60);

/// Returns the canonical locket with the relay `relay.example.org`, which issues the tokens that
/// bucket access is federated from.
fn relayed() -> Locket {
    let mut locket = locket();
    locket.relay = Some(Hostname::from_static("relay.example.org"));
    locket
}

/// Returns [`installed`] with a second app, `mirror`, at the hostname of `site`.
fn twice() -> Locket {
    let mut locket = installed();
    let mirror = app([CLOUD], [HOSTNAME]);
    locket.apps.insert(Name::from_static("mirror"), mirror);
    locket
}

/// The state outside the locket that a deploy changes: what each vendor's account contains, each
/// declaration in the database, the serial each host keeps, each path copied to each builder,
/// and the operations on each host's machine.
type Outside = (
    [Value; 3],
    Vec<Record>,
    [Option<u64>; 3],
    [Vec<StorePath>; 3],
    [Vec<Op>; 3],
);

/// Returns what is outside the locket of `sim`.
async fn outside(sim: &Sim) -> Outside {
    let accounts = [
        sim.cloudflare().contents(),
        sim.github().contents(),
        sim.google().contents(),
    ];
    let kept = HOSTS.map(|host| sim.host(&host).serial());
    let copied = HOSTS.map(|host| sim.nix().copied(&host));
    let ops = HOSTS.map(|host| sim.host(&host).machine().ops());
    let declarations = sim.records(&Envelope::TOPIC).await;
    (accounts, declarations, kept, copied, ops)
}

/// The GitHub owner's repository that [`unconsented`] describes again.
const REPOSITORY: &str = "site";

/// Returns the GitHub owner's settings, with [`REPOSITORY`] described as `description`.
fn owner(description: &str) -> Value {
    json!({ "repositories": { REPOSITORY: { "description": description } } })
}

/// Starts [`relayed`] with the GitHub owner [`OWNER`] and its repository [`REPOSITORY`], then
/// changes what a deploy acts on everywhere outside the locket: the system of `guest`, which nix
/// builds and its machine switches to; a bucket of `cloud` in the project [`PROJECT`]; the
/// repository's description; and a record of the zone that the locket owns and no longer
/// configures.
async fn unconsented() -> Sim {
    let mut locket = relayed();
    let accounts = locket.accounts.entry(Name::from_static("github"));
    accounts
        .or_default()
        .insert(OWNER.to_owned(), owner("the site"));
    let sim = Sim::new(locket).await;
    sim.change(&GUEST);
    let backups = Bucket {
        vendor: Name::from_static("google-cloud"),
        account: PROJECT.to_owned(),
        directory: "/run/secrets/buckets/backups".to_owned(),
        path: "buckets/backups".to_owned(),
    };
    sim.evaluate(&CLOUD, |evaluation| {
        evaluation.buckets.insert("backups".to_owned(), backups);
    });
    sim.configure(|locket| {
        let github = Name::from_static("github");
        let owners = locket.accounts.get_mut(&github).expect("the GitHub owner");
        owners.insert(OWNER.to_owned(), owner("the site, described again"));
    });
    let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
    let owned = infrastructure::owner(&locket.id());
    sim.cloudflare()
        .add("A", "old.example.org", "203.0.113.1", Some(&owned));
    sim
}

/// Asserts that a deploy of `sim`, a simulation of [`unconsented`], changes each part of
/// [`Outside`] from `before`, so that a test that finds them unchanged has declined something.
async fn changes_each_part(sim: &Sim, before: &Outside) {
    sim.deploy().await;
    let after = outside(sim).await;
    let vendors = ["cloudflare", "github", "google-cloud"].into_iter();
    let accounts = vendors.zip(before.0.iter().zip(&after.0));
    for (vendor, (before, after)) in accounts {
        assert_ne!(before, after, "a deploy changes {vendor}'s account");
    }
    assert_ne!(before.1, after.1, "a deploy publishes its declaration");
    assert_ne!(
        before.2, after.2,
        "a deploy hands each host its declaration"
    );
    assert_ne!(before.3, after.3, "a deploy copies to the builders");
    assert_ne!(before.4, after.4, "a deploy switches `guest`");
}

#[test]
fn nothing_outside_the_locket_changes_before_consent() {
    each_seed(async || {
        let sim = unconsented().await;
        let started = outside(&sim).await;
        let diff = sim.run(diff()).await;
        assert_matches!(diff.exit, Ok(Exit::Converged));
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(outside(&sim).await, started);
        changes_each_part(&sim, &started).await;
    });
}

#[test]
fn a_refusal_changes_nothing() {
    each_seed(async || {
        let sim = Sim::builder(twice())
            .lock("mirror", "github:example/site")
            .undeclared()
            .start()
            .await;
        let ops = HOSTS.map(|host| sim.host(&host).machine().ops());
        let shown = sim.run(deploy()).await;
        assert_matches!(
            shown.exit,
            Err(Refusal::Manifest(manifest::Error::Served(_)))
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
        let sim = Sim::builder(locket()).undeclared().start().await;
        let shown = sim
            .run(Verb::Deploy {
                locket: None,
                yes: false,
            })
            .await;
        assert_matches!(shown.exit, Err(Refusal::Unasked));
    });
}

#[test]
fn a_deploy_the_person_declines_changes_nothing() {
    each_seed(async || {
        let sim = unconsented().await;
        let started = outside(&sim).await;
        sim.type_line("n");
        let shown = sim
            .run(Verb::Deploy {
                locket: None,
                yes: false,
            })
            .await;
        assert_matches!(shown.exit, Err(Refusal::Cancelled));
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(outside(&sim).await, started);
        changes_each_part(&sim, &started).await;
    });
}

#[test]
fn the_first_declaration_is_serial_one() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        sim.deploy().await;
        assert_eq!(sim.declaration().serial, 1);
    });
}

#[test]
fn an_unchanged_declaration_is_not_signed_again() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let signed = sim.records(&Envelope::TOPIC).await;
        sim.deploy().await;
        assert_eq!(sim.records(&Envelope::TOPIC).await, signed);
    });
}

#[test]
fn a_first_deploy_hands_each_host_the_declaration() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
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
        let mut logs = locket();
        for builder in [LAPTOP, GUEST] {
            let host = logs.hosts.get_mut(&builder).expect("a builder");
            host.roles.insert(Role::Replica);
        }
        let sim = Sim::builder(logs).undeclared().start().await;
        for host in [LAPTOP, GUEST] {
            sim.host(&host).stop().await;
        }
        let first = sim.run(deploy()).await;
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
        assert_eq!(sim.records(&Envelope::TOPIC).await.len(), 1);
    });
}

#[test]
fn a_failed_build_fails_the_deploy_and_switches_no_host() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let ops = HOSTS.map(|host| sim.host(&host).machine().ops());
        let new = sim.change(&GUEST);
        sim.nix().fail(&new.derivation.path);
        let deployed = sim.run(deploy()).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        assert_eq!(HOSTS.map(|host| sim.host(&host).machine().ops()), ops);
    });
}

#[test]
fn a_deploy_in_which_no_host_changes_for_twenty_minutes_is_unfinished() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.change(&GUEST);
        sim.nix().hold();
        let started = tokio::time::Instant::now();
        let deployed = sim.run(deploy()).await;
        assert_matches!(deployed.exit, Ok(Exit::Unfinished));
        assert!(started.elapsed() >= TWENTY_MINUTES);
    });
}

#[test]
fn one_deploy_runs_at_a_time_on_a_machine() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        let (first, second) = tokio::join!(sim.run(deploy()), sim.run(deploy()));
        assert_matches!(
            (first.exit, second.exit),
            (Ok(Exit::Converged), Err(Refusal::Locked(_)))
                | (Err(Refusal::Locked(_)), Ok(Exit::Converged))
        );
    });
}

#[test]
fn a_diff_runs_beside_a_deploy() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let serial = sim.declaration().serial;
        sim.change(&GUEST);
        sim.nix().hold();
        let diffed = async {
            sim.until(async || (sim.declaration().serial > serial).then_some(()))
                .await;
            let diffed = sim.run(diff()).await;
            sim.nix().release();
            diffed
        };
        let (deployed, diffed) = tokio::join!(sim.run(deploy()), diffed);
        assert_matches!(diffed.exit, Ok(Exit::Converged));
        assert_matches!(deployed.exit, Ok(Exit::Converged));
    });
}

// `laptop` is stopped, so the copy to the builder of its platform fails after the declaration is
// sent; `cloud` and `guest` accepted it, and the deploy prints each line of following them.
#[test]
fn a_failed_copy_to_a_builder_still_follows_the_hosts_that_accepted_the_declaration() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.host(&LAPTOP).stop().await;
        sim.change(&CLOUD);
        let deployed = sim.run(deploy()).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        for host in [CLOUD, GUEST] {
            let followed = format!("Deployed {host}");
            assert!(deployed.text.contains(&followed), "{}", deployed.text);
        }
    });
}

#[test]
fn a_deploy_reserves_its_serial_before_it_hands_any_host_its_declaration() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let serial = sim.declaration().serial + 1;
        let guest = sim.host(&GUEST);
        guest.stop().await;
        sim.change(&CLOUD);
        let handed = async {
            let cloud = sim.host(&CLOUD);
            sim.until(async || (cloud.serial() == Some(serial)).then_some(()))
                .await;
            let published = sim.records(&Envelope::TOPIC).await.into_iter();
            let published = published.filter_map(|record| record.decode::<Envelope>().ok()?.value);
            let serials: Vec<u64> = published.map(|envelope| envelope.serial).collect();
            guest.start().await;
            serials
        };
        let (_, published) = tokio::join!(sim.run(deploy()), handed);
        assert!(published.contains(&serial), "{published:?}");
    });
}

#[test]
fn a_deploy_that_declares_another_primary_reserves_its_serial_with_the_running_one() {
    each_seed(async || {
        let mut replicated = locket();
        let guest = replicated.hosts.get_mut(&GUEST).expect("guest");
        guest.roles.insert(Role::Replica);
        let sim = Sim::new(replicated).await;
        sim.configure(|locket| {
            let guest = &mut locket.hosts.get_mut(&GUEST).expect("guest").roles;
            guest.remove(&Role::Replica);
            guest.insert(Role::Database);
            let cloud = &mut locket.hosts.get_mut(&CLOUD).expect("cloud").roles;
            cloud.remove(&Role::Database);
        });
        let promoted = sim.run(deploy()).await;
        assert_matches!(promoted.exit, Ok(Exit::Converged), "{}", promoted.text);
        assert_eq!(sim.declaration().database, GUEST);
    });
}

#[test]
fn the_command_learns_from_the_hosts_a_declaration_handed_to_them_alone() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let running = sim.declaration().serial + 1;
        let handed = sim.edited(|declaration| declaration.serial = running);
        for host in HOSTS {
            let hand = handed.clone();
            let taken = sim.operator().call(&kernel(host), hand).await;
            assert_matches!(taken, Ok(_));
        }
        sim.change(&GUEST);
        sim.deploy().await;
        assert_eq!(sim.declaration().serial, running + 1);
    });
}

#[test]
fn the_plan_shows_every_connection_and_each_providers_changes() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        let shown = sim.run(diff()).await;
        assert_matches!(shown.exit, Ok(Exit::Converged));
        expect![[r#"
            warning: `builder` reaches its hosts' programs or files: it can do anything its hosts can
            warning: `nix-darwin` reaches its hosts' programs or files: it can do anything its hosts can
            warning: `nixos` reaches its hosts' programs or files: it can do anything its hosts can
            warning: `shell` reaches its hosts' programs or files: it can do anything its hosts can
            + host cloud: aarch64-linux on google-cloud acme {"machine-type":"c4a-standard-1","zone":"australia-southeast1-b"}
            + host guest: aarch64-linux
            + host laptop: aarch64-darwin
            + component builder: on guest, laptop
            + component cloudflare: at the operator's site
            + component database: on cloud, guest, laptop and at the operator's site
            + component edge: on cloud, guest, laptop and at the operator's site
            + component google-cloud: at the operator's site
            + component kernel: on cloud, guest, laptop and at the operator's site
            + component nix-darwin: on laptop
            + component nixos: on cloud, guest
            + component shell: on cloud, guest, laptop
            + component site: on cloud
            + topic locket.build.v3: kept 30 days
            + topic locket.certificate.v4: kept 90 days
            + topic locket.declaration.v8: kept forever
            + topic locket.diagnostic.v3: kept 30 days
            + topic locket.failure.v1: kept 30 days
            + topic locket.status.v5: compacted to the newest event per key
            + topic locket.switch.v4: kept forever
            + bodies: each member's disk
            + builders: guest (aarch64-linux), laptop (aarch64-darwin)
            + database: cloud
            + edges: cloud
            + connections builder: locket:database/read of database for locket.build.v3; locket:database/write of database for locket.build.v3; locket:kernel/host of kernel; locket:kernel/programs of kernel; locket:key/derive of kernel for nix-cache; locket:nix/peer of builder; wasi:filesystem/preopens of kernel for /
            + connections cloudflare: wasi:http/client of edge for api.cloudflare.com
            + connections edge: locket:database/read of database for locket.certificate.v4; locket:database/write of database for locket.certificate.v4; locket:edge/edge of edge; locket:kernel/apps of kernel; locket:kernel/host of kernel; locket:key/derive of kernel for egress/*; locket:key/open of kernel for account-key, key:*; wasi:filesystem/preopens of kernel for /state; wasi:sockets/ip-name-lookup of kernel; wasi:sockets/types of kernel
            + connections google-cloud: wasi:http/client of edge for cloudresourcemanager.googleapis.com, compute.googleapis.com, iam.googleapis.com, oauth2.googleapis.com, storage.googleapis.com
            + connections nix-darwin: locket:database/read of database for locket.switch.v4; locket:database/write of database for locket.switch.v4; locket:kernel/host of kernel; locket:kernel/programs of kernel; locket:key/open of kernel for secrets; locket:key/token of kernel; locket:nix/cache of builder; wasi:filesystem/preopens of kernel for /
            + connections nixos: locket:database/read of database for locket.failure.v1, locket.switch.v4; locket:database/write of database for locket.failure.v1, locket.switch.v4; locket:kernel/host of kernel; locket:kernel/programs of kernel; locket:key/open of kernel for secrets; locket:key/token of kernel; locket:nix/cache of builder; wasi:filesystem/preopens of kernel for /
            + connections shell: locket:kernel/programs of kernel; locket:key/derive of kernel for ssh-host; wasi:filesystem/preopens of kernel for /, /state
            + connections site: none
            + google-cloud acme: machine cloud aarch64-linux {"zone":"australia-southeast1-b","machine-type":"c4a-standard-1"}
            + cloudflare example.org: example.org (planned after the hosts receive the declaration)
            + build app site: /nix/store/dpwr4m3frkjnzy0n4bmcyrd66kr74cgc-site.drv on aarch64-linux
            + build system for cloud: /nix/store/3j66va3v1jai8v16s7jh0hr3y56ryh5m-system-cloud-1.drv on aarch64-linux
            + build system for guest: /nix/store/3ld4qmacqz88jyindxdp4pz1w3smmhl6-system-guest-1.drv on aarch64-linux
            + build system for laptop: /nix/store/pc38ikzx72b0vzymvh9f7qv9nxpca5q1-system-laptop-1.drv on aarch64-darwin
            ~ cloud switches to /nix/store/kp4aprva622n91mjpqfanb6d32wamv47-system-cloud-1, if it builds and activates
            ~ guest switches to /nix/store/nfw3nlqnlqmlr2mmlb6zmlm85pczig53-system-guest-1, if it builds and activates
            ~ laptop switches to /nix/store/z7asrw9nsykr0jl7ahp73ii7pkv8h4bl-system-laptop-1, if it builds and activates
            + certificate for example.org, if the CA issues it
            note: whether these hosts restart was not observed, as what they boot now is not known: cloud, guest
            note: `site` is not built on this machine: the diff does not run its code
                Finished diff in 0.00s
        "#]]
        .assert_eq(&shown.text);
    });
}

#[test]
fn status_shows_each_hosts_serial_and_components() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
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
            HOST    VERSION  SERIAL  RUNNING
            cloud   x.y.z    1       6/6
            guest   x.y.z    1       6/6
            laptop  x.y.z    1       6/6
        "#]]
        .assert_eq(&shown.text.replace(identity::VERSION, "x.y.z"));
    });
}

#[test]
fn a_macs_guest_is_created_when_the_mac_switches_and_then_receives_the_declaration() {
    each_seed(async || {
        let sim = Sim::builder(guested()).undeclared().start().await;
        let shown = sim.deploy().await;
        let line = "+ host vm: aarch64-linux";
        assert!(
            shown.text.lines().any(|shown| shown == line),
            "{}",
            shown.text
        );
        let declared = sim.host(&VM).declaration();
        assert_eq!(declared.map(|declaration| declaration.serial), Some(1));
        let placer = &sim.declaration().components[&Name::from_static("nix-darwin")];
        let Some(Item(sealed)) = placer.sealed.get(schema::secrets::ITEM) else {
            panic!("the Mac's sealed files are no item: {:?}", placer.sealed);
        };
        assert_eq!(sealed.keys().collect::<Vec<_>>(), [&LAPTOP]);
    });
}

/// Returns [`guested`] with [`VM`] a replica of the database.
fn replicated() -> Locket {
    let mut locket = guested();
    let vm = locket.hosts.get_mut(&VM).expect("vm");
    vm.roles.insert(Role::Replica);
    locket
}

#[test]
fn a_first_deploy_is_refused_before_anything_changes_while_a_replica_is_an_uncreated_guest() {
    each_seed(async || {
        let sim = Sim::builder(replicated()).undeclared().start().await;
        let shown = sim.run(deploy()).await;
        assert_matches!(
            shown.exit,
            Err(Refusal::Manifest(manifest::Error::Uncreated { guest, .. })) if guest == VM
        );
        assert_eq!(sim.google().writes(), []);
        for host in [LAPTOP, GUEST] {
            assert!(sim.host(&host).declaration().is_none(), "{host}");
        }
    });
}

#[test]
fn a_first_deploy_whose_replica_is_a_guest_converges_once_the_guest_runs() {
    each_seed(async || {
        let sim = Sim::builder(replicated()).undeclared().start().await;
        sim.host(&VM).start().await;
        sim.deploy().await;
        let declared = sim.host(&VM).declaration();
        assert_eq!(declared.map(|declaration| declaration.serial), Some(1));
    });
}

#[test]
fn a_change_that_fails_stops_only_what_follows_from_it() {
    each_seed(async || {
        let backup = Bucket {
            vendor: Name::from_static("google-cloud"),
            account: "acme".to_owned(),
            directory: "/run/secrets/buckets/backup".to_owned(),
            path: "buckets/backup".to_owned(),
        };
        let sim = Sim::builder(relayed())
            .evaluate(&CLOUD, move |evaluation| {
                evaluation.buckets.insert("backup".to_owned(), backup);
            })
            .start()
            .await;
        for bucket in sim.google().buckets.values_mut() {
            bucket["location"] = json!("US");
        }
        sim.change(&GUEST);
        let deployed = sim.run(deploy()).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        let declaration = sim.declaration();
        assert_eq!(declaration.serial, 2);
        for name in HOSTS {
            let host = sim.host(&name);
            let status = Status {
                addresses: host.addresses(),
                ..schema::test::status(&declaration, &name)
            };
            assert_eq!(sim.status(&name).await, Some(status));
        }
    });
}

#[test]
fn a_late_plan_applies_only_what_was_consented() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let stale = json!({ "id": "r0", "zone_id": "z1", "type": "A", "name": "old.example.org",
            "content": "203.0.113.1", "ttl": 1, "comment": infrastructure::owner(&locket.id()) });
        sim.cloudflare().records.push(stale.clone());
        let shown = sim.run(deploy()).await;
        assert_matches!(shown.exit, Ok(Exit::Failed));
        let names = |sim: &Sim| -> Vec<Value> {
            let records = sim.cloudflare().records.clone();
            records
                .iter()
                .map(|record| record["name"].clone())
                .collect()
        };
        assert_eq!(
            names(&sim),
            [json!("old.example.org"), json!("example.org")]
        );
        sim.deploy().await;
        assert_eq!(names(&sim), [json!("example.org")]);
    });
}

#[test]
fn an_installed_edge_is_addressed_where_it_answers_the_declaration() {
    each_seed(async || {
        let sim = Sim::builder(installed()).undeclared().start().await;
        sim.deploy().await;
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let address = sim.host(&CLOUD).addresses().into_iter().next();
        let address = address.expect("an address");
        let record = json!({ "id": "r1", "zone_id": "z1", "type": "A", "name": "example.org",
            "content": address.to_string(), "ttl": 1, "comment": infrastructure::owner(&locket.id()) });
        assert_eq!(sim.cloudflare().records, [record]);
    });
}

/// Returns each request that created a vendor resource in `sim`: each `POST` to a vendor's API,
/// in order of its method and path.
fn created(sim: &Sim) -> Vec<(Method, String)> {
    let writes = [
        sim.cloudflare().writes(),
        sim.github().writes(),
        sim.google().writes(),
    ];
    let posts = writes.into_iter().flatten();
    let mut created: Vec<_> = posts
        .filter(|(method, _)| *method == Method::POST)
        .collect();
    created.sort();
    created
}

#[test]
fn a_deploy_interrupted_at_any_moment_converges_once_run_again() {
    each_seed(async || {
        let whole = Sim::builder(locket()).undeclared().start().await;
        let began = tokio::time::Instant::now();
        whole.deploy().await;
        let (lasted, once) = (began.elapsed(), created(&whole));
        drop(whole);
        let sim = Sim::builder(locket()).undeclared().start().await;
        let mut random = StdRng::seed_from_u64(sim.seed());
        let moment = lasted * random.random_range(0..=1_000) / 1_000;
        drop(sim.interrupt(deploy(), moment).await);
        sim.deploy().await;
        sim.settled().await;
        let envelopes = sim.records(&Envelope::TOPIC).await.into_iter();
        let serials: Vec<u64> = envelopes
            .filter_map(|record| Some(record.decode::<Envelope>().ok()?.value?.serial))
            .collect();
        assert!(serials.is_sorted_by(|a, b| a < b), "{serials:?}");
        assert_eq!(created(&sim), once, "interrupted after {moment:?}");
    });
}
