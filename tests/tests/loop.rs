//! The five ideas, end to end: a deploy converges every host on the same declaration, a request
//! returns the same result wherever its handler runs, and a recreated host converges at the next
//! deploy, whatever each host's clock reads.

use std::assert_matches;
use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use manifest::{Bucket, Locket};
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::database::Record;
use schema::kernel::Status;
use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP};
use schema::{Hostname, Name, OPERATOR, Placement, Site, TopicName};
use tests::acme::First;
use tests::guests::prover::Check;
use tests::guests::prover::bindings::verify::prover::prover::Proof;
use tests::vendors::{Failing, PROJECT, Vendor as _};
use tests::{
    EPOCH, Exit, Fault, Line, Op, PLAIN, Reached, Sim, Workload, app, deploy, each_seed, installed,
    locket,
};

#[test]
fn a_deploy_converges_every_host_on_the_declaration() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        assert_matches!(sim.run(deploy()).await.exit, Ok(Exit::Converged));
        let declaration = sim.declaration();
        for host in [LAPTOP, GUEST, CLOUD] {
            let running = sim.host(&host);
            let status = Status {
                addresses: running.addresses(),
                ..schema::test::status(&declaration, &host)
            };
            assert_eq!(sim.status(&host).await, Some(status));
        }
    });
}

#[test]
fn a_deploy_switches_only_hosts_whose_system_changed() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let started = [LAPTOP, CLOUD].map(|host| sim.host(&host).machine().ops());
        let new = sim.change(&GUEST);
        sim.deploy().await;
        let ops = sim.host(&GUEST).machine().ops();
        assert!(ops.contains(&Op::Activated(new.path)));
        assert_eq!(
            [LAPTOP, CLOUD].map(|host| sim.host(&host).machine().ops()),
            started
        );
    });
}

#[test]
fn a_request_answers_the_same_on_this_host_or_another() {
    each_seed(async || {
        let mut locket = locket();
        for (name, host) in [("prover", GUEST), ("near", GUEST), ("far", CLOUD)] {
            let name = Name::from_static(name);
            locket.apps.insert(name, app(host, []));
        }
        let sim = Sim::builder(locket)
            .app("github:test/prover", "prover", PLAIN)
            .app("github:test/near", "verifier", PLAIN)
            .app("github:test/far", "verifier", PLAIN)
            .start()
            .await;
        let placed = |component: &str, host| Placement {
            component: component.parse().expect("a component's name"),
            site: Site::Host(host),
        };
        let near = sim.component(&placed("near", GUEST));
        let far = sim.component(&placed("far", CLOUD));
        let check = || Check {
            proof: Proof {
                digest: b"workload".to_vec(),
                took: 1,
            },
        };
        let prover = placed("prover", GUEST);
        let here = near.call(&prover, check()).await;
        let there = far.call(&prover, check()).await;
        assert_eq!([here, there], [Ok(true), Ok(true)]);
    });
}

#[test]
fn a_host_created_again_converges_at_the_next_deploy() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        sim.deploy().await;
        let guest = sim.host(&GUEST);
        guest.lose().await;
        // For a minute the database records only what the machine before it did.
        sim.partition(&GUEST, &CLOUD);
        let recorded = async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            sim.heal(&GUEST, &CLOUD);
        };
        tokio::join!(sim.deploy(), recorded);
        let declaration = sim.declaration();
        let system = declaration.hosts[&GUEST].system.clone();
        let system = system.map(|system| system.path);
        eprintln!(
            "DEBUG serial {} runs {:?} wants {system:?}",
            declaration.serial,
            guest.machine().state().current
        );
        let switched = async || (Some(guest.machine().state().current) == system).then_some(());
        let since = tokio::time::Instant::now();
        sim.until(switched).await;
        eprintln!("DEBUG switched after {:?}", since.elapsed());
        sim.settled().await;
        let status = Status {
            addresses: guest.addresses(),
            ..schema::test::status(&declaration, &GUEST)
        };
        assert_eq!(sim.status(&GUEST).await, Some(status));
    });
}

#[test]
fn a_database_created_again_converges_at_the_next_deploy() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.settled().await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        sim.host(&CLOUD).lose().await;
        sim.deploy().await;
    });
}

/// The minimum time that a run of [`a_run_replays_identically_from_its_seed`] runs under faults.
const FAULTED: Duration = Duration::from_secs(60);

/// The longest a run of [`a_run_replays_identically_from_its_seed`] runs under faults before it
/// deploys, so that its deploy begins at any point of the schedule.
const BEFORE: Duration = Duration::from_secs(30);

/// The recorded outcome of a run of [`a_run_replays_identically_from_its_seed`].
#[derive(Debug, PartialEq)]
struct Recorded {
    seed: u64,
    faults: Vec<Fault>,
    /// How its deploy ended: its exit, or its refusal, which a deploy cut off from the database
    /// ends with.
    exit: Result<Exit, String>,
    /// Every line that the hosts' kernels output.
    lines: Vec<Line>,
    /// Every record of every topic in the declaration, by topic.
    topics: Vec<(TopicName, Vec<Record>)>,
}

/// Runs the canonical locket under faults drawn from the seed for at least [`FAULTED`], with a
/// deploy of a changed system that begins at a time drawn from the seed, then heals it and deploys
/// again, which converges with each machine running its declared system. Returns the recorded
/// outcome.
async fn recorded() -> Recorded {
    let sim = Sim::new(locket()).await;
    let faults = sim.faults(&[OPERATOR, GUEST, CLOUD]);
    sim.change(&GUEST);
    let before = StdRng::seed_from_u64(sim.seed()).random_range(Duration::ZERO..BEFORE);
    let deployed = async {
        tokio::time::sleep(before).await;
        sim.run(deploy()).await
    };
    let faulted = tokio::time::sleep(FAULTED);
    let (deployed, ()) = tokio::join!(deployed, faulted);
    let faults = faults.end().await;
    sim.deploy().await;
    for (host, declared) in sim.declaration().hosts {
        let system = declared.system.map(|system| system.path);
        let current = sim.host(&host).machine().state().current;
        assert!(
            system.is_none_or(|system| system == current),
            "`{host}` runs {current}"
        );
    }
    sim.count(&[Reached::ConfirmationCutOff]);
    sim.settled().await;
    let mut topics = Vec::new();
    for topic in sim.declaration().topics().into_keys() {
        let records = sim.records(&topic).await;
        topics.push((topic, records));
    }
    Recorded {
        seed: sim.seed(),
        faults,
        exit: deployed.exit.map_err(|refusal| format!("{refusal:?}")),
        lines: sim.lines(),
        topics,
    }
}

#[test]
fn a_run_replays_identically_from_its_seed() {
    let runs = [(); 2].map(|()| {
        let ran = RefCell::new(Vec::new());
        each_seed(async || {
            let run = recorded().await;
            ran.borrow_mut().push(run);
        });
        ran.into_inner()
    });
    let [first, second] = runs;
    for (first, second) in first.iter().zip(&second) {
        let seed = first.seed;
        assert_eq!(first.faults, second.faults, "the faults of seed {seed}");
        assert_eq!(first.exit, second.exit, "the deploy's end of seed {seed}");
        for ((topic, first), (_, second)) in first.topics.iter().zip(&second.topics) {
            let differs = first.iter().zip(second).position(|(one, two)| one != two);
            let at = differs.unwrap_or(first.len().min(second.len()));
            assert_eq!(
                first.get(at),
                second.get(at),
                "the record at {at} of `{topic}` of seed {seed}, of {} and {}",
                first.len(),
                second.len()
            );
        }
        assert_eq!(first, second, "the run of seed {seed}");
    }
    assert_eq!(first.len(), second.len());
}

#[test]
fn hosts_whose_clocks_disagree_by_minutes_deploy_renew_certificates_and_refresh_tokens() {
    each_seed(async || {
        let relayed = Locket {
            relay: Some(Hostname::from_static("relay.example.org")),
            ..installed()
        };
        let backups = Bucket {
            vendor: Name::from_static("google-cloud"),
            account: PROJECT.to_owned(),
            directory: "/run/secrets/buckets/backups".to_owned(),
            path: "buckets/backups".to_owned(),
        };
        let sim = Sim::builder(relayed)
            .acme(First::Ending)
            .evaluate(&CLOUD, |evaluation| {
                evaluation.buckets.insert("backups".to_owned(), backups);
            })
            .skewed()
            .start()
            .await;
        let ending = EPOCH + Duration::from_secs(24 * 60 * 60);
        let renewed = async || {
            let tls = sim
                .tcp(&HOSTNAME, 443)
                .await
                .tls(HOSTNAME.as_str())
                .await
                .ok()?;
            let (_, leaf) = x509_parser::parse_x509_certificate(tls.presented()?).ok()?;
            let expires = leaf.validity().not_after.timestamp();
            (u64::try_from(expires).ok()? > ending.as_secs()).then_some(())
        };
        sim.until(renewed).await;
        let cloud = sim.host(&CLOUD);
        let token = || {
            let mut files = cloud.files("run/secrets");
            files.remove(Path::new("buckets/backups/token"))
        };
        let first = sim.until(async || token()).await;
        tokio::time::sleep(Duration::from_secs(30 * 60)).await;
        let second = sim
            .until(async || token().filter(|token| *token != first))
            .await;
        let second = String::from_utf8(second).expect("a token");
        let claims = second.split('.').nth(1).expect("a token's claims");
        let claims = URL_SAFE_NO_PAD.decode(claims).expect("base64url");
        let claims: serde_json::Value = serde_json::from_slice(&claims).expect("JSON");
        let audience = claims["aud"].as_str().expect("an audience");
        let admitted = sim.google().admits(audience, &second, sim.now());
        assert_eq!(admitted.as_deref(), claims["sub"].as_str());
    });
}

/// The changes a run of
/// [`a_locket_converges_once_healed_whatever_changes_were_deployed_under_faults`] draws.
const CHANGES: usize = 10;

/// The longest a person waits for a deploy of a change before interrupting it: longer than a
/// deploy in which no host changes takes to end unfinished.
const PATIENCE: Duration = Duration::from_secs(30 * 60);

#[test]
fn a_locket_converges_once_healed_whatever_changes_were_deployed_under_faults() {
    each_seed(async || {
        let sim = Workload::builder().start().await;
        let mut workload = Workload::new(&sim);
        let faults = sim.faults(&[OPERATOR, LAPTOP, GUEST, CLOUD]);
        let failing = Failing::drawn(sim.seed());
        sim.cloudflare().fail(failing);
        sim.google().fail(failing);
        for _ in 0..CHANGES {
            workload.change(&sim).await;
            let deployed = sim.interrupt(deploy(), PATIENCE).await;
            workload.deployed(&sim, deployed);
        }
        faults.end().await;
        sim.cloudflare().fail(Failing::default());
        sim.google().fail(Failing::default());
        workload.heal(&sim);
        sim.deploy().await;
        for (host, declared) in sim.declaration().hosts {
            let system = declared.system.map(|system| system.path);
            let current = sim.host(&host).machine().state().current;
            assert!(
                system.is_none_or(|system| system == current),
                "`{host}` runs {current}"
            );
        }
        sim.settled().await;
        sim.count(&Workload::REACHED);
    });
}
