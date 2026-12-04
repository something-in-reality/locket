//! A locket of hosts in one process ([`daemon::test_utils::Locket`]): converging, units joining,
//! builders taking jobs, the log moving, and a new locket coming up on its relays.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, TcpListener};

use control::job::{Job, Run, State};
use daemon::test_utils::{Locket, eventually};
use futures_util::StreamExt as _;
use identity::RelayUrl;
use iroh::Watcher as _;
use iroh_relay::server::{CertConfig, RelayConfig, Server, ServerConfig, TlsConfig};
use log::Record;
use nix::{Platform, StorePath};

/// The platform of a Mac in a test.
const MAC: Platform = Platform::Aarch64Darwin;

// Three hosts converge to a `Declaration`: the builder unit on the store host builds each system
// from the job `deploy` submits, and each host installs it and switches. A unit joins with the
// credential its host placed, and reaches the log but not its host's ssh.
#[tokio::test(flavor = "multi_thread")]
async fn three_hosts_converge_and_a_unit_joins_with_its_placed_credential() {
    let locket = Locket::new(&[
        ("a", Platform::CURRENT),
        ("b", Platform::CURRENT),
        ("c", Platform::CURRENT),
    ])
    .await;
    locket.boot("a", locket.config(&["a"], &["builder"]));
    locket.boot("b", locket.config(&["a"], &[]));
    locket.boot("c", locket.config(&["a"], &[]));
    locket.start().await;
    let _builder = locket.hosts["a"].builder();

    let configs = BTreeMap::from([
        ("a", locket.config(&["a"], &["builder"])),
        ("b", locket.config(&["a"], &["runner"])),
        ("c", locket.config(&["a"], &[])),
    ]);
    locket
        .deploy(&["a"], &[("a", "builder"), ("b", "runner")], &configs)
        .await;
    locket.converged().await;

    let runner = locket.hosts["b"]
        .client("runner")
        .await
        .expect("the unit joins");
    let b = identity::EndpointId::from(locket.hosts["b"].id);
    let blobs = runner.endpoint().connect(b, &blob::ALPN).await;
    blobs.expect("a unit reaches its host's blob store");
    // The host closes a connection it does not admit as soon as it is made.
    if let Ok(ssh) = runner.endpoint().connect(b, &ssh::ALPN).await {
        let closed = tokio::time::timeout(daemon::test_utils::WAIT, ssh.closed()).await;
        closed.expect("the host closes a unit's ssh connection");
    }
}

// A job is taken by the builder of its platform and run, and its `Run` read from the log: a
// Linux job by the Linux host's builder, a darwin job by the Mac's.
#[tokio::test(flavor = "multi_thread")]
async fn each_builder_takes_the_jobs_of_its_platform() {
    let locket = Locket::new(&[("a", Platform::CURRENT), ("mac", MAC)]).await;
    locket.boot("a", locket.config(&["a"], &["builder"]));
    locket.boot("mac", locket.config(&["a"], &["builder"]));
    locket.start().await;
    let _builders = [locket.hosts["a"].builder(), locket.hosts["mac"].builder()];
    let configs = BTreeMap::from([
        ("a", locket.config(&["a"], &["builder"])),
        ("mac", locket.config(&["a"], &["builder"])),
    ]);
    let units = [("a", "builder"), ("mac", "builder")];
    locket.deploy(&["a"], &units, &configs).await;
    locket.converged().await;

    let mut jobs = BTreeMap::new();
    for (host, platform) in [("a", Platform::CURRENT), ("mac", MAC)] {
        let derivation = locket
            .store()
            .derivation::<StorePath>(host, Ok(host.to_owned()));
        jobs.insert(host, locket.submit(platform, &[derivation]).await);
    }
    let finished = |runs: &[Record<Run>], job| {
        runs.iter()
            .find(|run| {
                run.payload.job == job && matches!(run.payload.state, State::Finished { .. })
            })
            .cloned()
    };
    let mut folded = locket
        .log()
        .fold(Vec::<Record<Run>>::push)
        .await
        .expect("the runs");
    let both = folded.wait_for(|runs| jobs.values().all(|job| finished(runs, *job).is_some()));
    let runs = tokio::time::timeout(daemon::test_utils::WAIT, both)
        .await
        .expect("both jobs run")
        .expect("the fold")
        .clone();
    for (host, job) in jobs {
        let run = finished(&runs, job).expect("the run");
        let builder = locket.unit(host, "builder", control::Grant::default());
        assert_eq!(run.author, identity::EndpointId::from(builder.id), "{host}");
        assert!(
            matches!(run.payload.state, State::Finished { result: Ok(_), .. }),
            "{run:?}"
        );
    }
}

// Naming another store host first in `store` hands the log over to it: once the locket has
// converged on that, with the old first store host stopped, the log still takes the operator's
// records and the new first store host converges again.
#[tokio::test(flavor = "multi_thread")]
async fn the_log_is_handed_over_to_a_newly_named_first_store_host() {
    let locket = Locket::new(&[("a", Platform::CURRENT), ("b", Platform::CURRENT)]).await;
    let config = |stores: &[&str]| locket.config(stores, &["builder"]);
    locket.boot("a", config(&["a"]));
    locket.boot("b", config(&["a"]));
    locket.start().await;
    let _builders = [locket.hosts["a"].builder(), locket.hosts["b"].builder()];
    let units = [("a", "builder"), ("b", "builder")];
    let both = |stores: &[&str]| BTreeMap::from([("a", config(stores)), ("b", config(stores))]);
    locket.deploy(&["a", "b"], &units, &both(&["a", "b"])).await;
    locket.converged().await;
    locket.deploy(&["b", "a"], &units, &both(&["b", "a"])).await;
    locket.converged().await;

    locket.hosts["a"].stop().await;
    let configs = BTreeMap::from([
        ("a", config(&["b"])),
        ("b", locket.config(&["b"], &["builder", "other"])),
    ]);
    locket
        .deploy(&["b"], &[("b", "builder"), ("b", "other")], &configs)
        .await;
    locket
        .until("b to run its third system", |folds| {
            let b = locket.hosts["b"].id;
            let newest = folds.declaration().expect("a declaration");
            let system = newest.payload.build(b).expect("b's build").system();
            folds
                .running(b)
                .is_some_and(|running| running.payload.system == system)
        })
        .await;
}

/// A Linux platform other than this machine's, which no builder but a test's own has.
fn other_linux() -> Platform {
    match Platform::CURRENT {
        Platform::X86_64Linux => Platform::Aarch64Linux,
        _ => Platform::X86_64Linux,
    }
}

// A host booted from the base image, which runs the builder, builds its own system once the
// newest `Declaration` names its builder, when no other builder has its platform.
#[tokio::test(flavor = "multi_thread")]
async fn a_base_image_host_named_a_builder_builds_its_own_system() {
    let locket = Locket::new(&[("a", Platform::CURRENT), ("b", other_linux())]).await;
    locket.boot("a", locket.config(&["a"], &["builder"]));
    locket.boot("b", locket.config(&["a"], &["builder"]));
    locket.start().await;
    let _builders = [locket.hosts["a"].builder(), locket.hosts["b"].builder()];
    let configs = BTreeMap::from([
        ("a", locket.config(&["a"], &["builder"])),
        ("b", locket.config(&["a"], &["builder", "runner"])),
    ]);
    let units = [("a", "builder"), ("b", "builder"), ("b", "runner")];
    locket.deploy(&["a"], &units, &configs).await;
    locket.converged().await;

    let mut runs = locket
        .log()
        .fold(Vec::<Record<Run>>::push)
        .await
        .expect("the runs");
    let builder =
        identity::EndpointId::from(locket.unit("b", "builder", control::Grant::default()).id);
    let built = runs.wait_for(|runs| {
        runs.iter().any(|run| {
            run.author == builder
                && matches!(run.payload.state, State::Finished { result: Ok(_), .. })
        })
    });
    let built = tokio::time::timeout(daemon::test_utils::WAIT, built).await;
    built
        .expect("`b`'s builder builds its system")
        .expect("the fold");
}

// A host booted from the base image that a later `Declaration` names a store host follows the
// log: it converges, and the log read from it alone holds that `Declaration`. The leader's system
// stays as it is, so its log answers throughout.
#[tokio::test(flavor = "multi_thread")]
async fn a_base_image_host_named_a_store_host_later_follows_the_log() {
    let locket = Locket::new(&[("a", Platform::CURRENT), ("b", Platform::CURRENT)]).await;
    let a = locket.config(&["a"], &["builder"]);
    locket.boot("a", a.clone());
    locket.boot("b", locket.config(&["a"], &[]));
    locket.start().await;
    let _builder = locket.hosts["a"].builder();
    let first = BTreeMap::from([("a", a.clone())]);
    locket.deploy(&["a"], &[("a", "builder")], &first).await;
    locket.converged().await;

    let both = BTreeMap::from([("a", a), ("b", locket.config(&["a", "b"], &["runner"]))]);
    let units = [("a", "builder"), ("b", "runner")];
    let second = locket.deploy(&["a", "b"], &units, &both).await;
    locket.converged().await;

    // `b` refuses a read until its copy of the log holds what admits the reader.
    let from_b = log::Log::new(locket.operator().clone(), [locket.hosts["b"].id]);
    let held = async {
        loop {
            if let Ok(mut folds) = control::Folds::fold(&from_b).await {
                let newest = |folds: &control::fold::Ref<'_>| {
                    folds.declaration().map(|newest| newest.offset)
                };
                folds
                    .wait_for(|folds| newest(folds) == Some(second))
                    .await
                    .expect("the folds");
                return;
            }
            tokio::time::sleep(daemon::test_utils::BACKOFF).await;
        }
    };
    let held = tokio::time::timeout(daemon::test_utils::WAIT, held).await;
    held.expect("`b` holds the second declaration");
}

// A host named a store host converges and follows the log though the leader restarts before
// the host serves its copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_store_host_follows_a_leader_that_restarts_before_it_serves() {
    let locket = Locket::new(&[("a", Platform::CURRENT), ("b", Platform::CURRENT)]).await;
    let a = locket.config(&["a"], &["builder"]);
    locket.boot("a", a.clone());
    locket.boot("b", locket.config(&["a"], &[]));
    locket.start().await;
    let _builder = locket.hosts["a"].builder();
    let first = BTreeMap::from([("a", a.clone())]);
    locket.deploy(&["a"], &[("a", "builder")], &first).await;
    locket.converged().await;

    let both = BTreeMap::from([("a", a), ("b", locket.config(&["a", "b"], &["runner"]))]);
    let units = [("a", "builder"), ("b", "runner")];
    locket.deploy(&["a", "b"], &units, &both).await;
    locket.hosts["a"].stop().await;
    locket.hosts["a"].start().await;
    locket.converged().await;
}

// The operator's live fold outlasts the store host's daemon restarting, as every switch restarts
// it: the operator signs in to the new process, and a record it commits after the restart reaches
// the fold.
#[tokio::test(flavor = "multi_thread")]
async fn an_operator_fold_outlasts_the_store_host_restarting() {
    let locket = Locket::new(&[("a", Platform::CURRENT)]).await;
    locket.boot("a", locket.config(&["a"], &[]));
    locket.start().await;
    let folded = locket
        .log()
        .fold(|offsets: &mut Vec<_>, record: Record<Job>| {
            offsets.push(record.offset);
        });
    let folded = folded.await.expect("the fold");
    let before = locket.submit(Platform::CURRENT, &[]).await;
    eventually("the fold to hold the first job", || {
        folded.borrow().contains(&before)
    })
    .await;

    locket.hosts["a"].stop().await;
    locket.hosts["a"].start().await;
    let after = locket.submit(Platform::CURRENT, &[]).await;
    eventually("the fold to hold the job after the restart", || {
        folded.borrow().contains(&after)
    })
    .await;
}

/// Serves a relay on `port` of 127.0.0.1, admitting every endpoint, as the edge serves the
/// locket's.
async fn serve_relay(port: u16) -> Server {
    let (_, server_config) = iroh_relay::server::testing::self_signed_tls_certs_and_config();
    let tls = TlsConfig::new(
        (Ipv4Addr::LOCALHOST, port),
        CertConfig::Manual { server_config },
    );
    let mut relay = RelayConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.tls = Some(tls);
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    Server::spawn(config).await.expect("the relay serves")
}

// A new locket comes up with every host on the base image while the locket's relay is not yet
// served: the first store host leads a new log, reached through the relays standing for n0's;
// the operator publishes, each host's builder builds its system, and the hosts converge. Once the
// edge serves the locket's relay and n0's relays are gone, the endpoints home on it and the hosts
// converge again.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_locket_comes_up_on_the_base_image_before_its_relay_is_served() {
    let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    let port = free.local_addr().expect("an address").port();
    drop(free);
    let relay: RelayUrl = format!("https://127.0.0.1:{port}")
        .parse()
        .expect("a relay URL");
    let (_, n0, n0_server) = iroh::test_utils::run_relay_server()
        .await
        .expect("a relay server");
    let hosts = [("a", Platform::CURRENT), ("b", Platform::CURRENT)];
    let locket = Locket::relayed(&hosts, &["a"], relay.clone(), n0).await;
    for host in ["a", "b"] {
        locket.boot(host, locket.config(&[], &["builder"]));
    }
    locket.start().await;
    let _builders = [locket.hosts["a"].builder(), locket.hosts["b"].builder()];
    let units = [("a", "builder"), ("b", "builder")];
    let first = BTreeMap::from([
        ("a", locket.config(&["a"], &["builder"])),
        ("b", locket.config(&["a"], &["builder"])),
    ]);
    locket.deploy(&["a"], &units, &first).await;
    locket.converged().await;

    let _relay = serve_relay(port).await;
    drop(n0_server);
    let homed = async {
        let mut homes = locket.operator().get_ref().home_relay_status().stream();
        while let Some(homes) = homes.next().await {
            if homes
                .iter()
                .any(|home| *home.url() == relay && home.is_connected())
            {
                return;
            }
        }
    };
    let homed = tokio::time::timeout(daemon::test_utils::WAIT, homed).await;
    homed.expect("the operator homes on the locket's relay");
    let second = BTreeMap::from([
        ("a", locket.config(&["a"], &["builder"])),
        ("b", locket.config(&["a"], &["builder", "runner"])),
    ]);
    let units = [("a", "builder"), ("b", "builder"), ("b", "runner")];
    locket.deploy(&["a"], &units, &second).await;
    locket.converged().await;
}
