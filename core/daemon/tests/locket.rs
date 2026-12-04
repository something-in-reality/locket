//! A locket of hosts in one process ([`daemon::test_utils::Locket`]): converging, units joining,
//! builders taking jobs, and the log moving.

use std::collections::BTreeMap;

use control::job::{Run, State};
use daemon::test_utils::Locket;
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
    locket.boot("a", locket.config("a", true, &["builder"]));
    locket.boot("b", locket.config("b", false, &[]));
    locket.boot("c", locket.config("c", false, &[]));
    locket.start().await;
    let _builder = locket.hosts["a"].builder();

    let configs = BTreeMap::from([
        ("a", locket.config("a", true, &["builder"])),
        ("b", locket.config("b", false, &["runner"])),
        ("c", locket.config("c", false, &[])),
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

// A job `locket build` submits is taken by the builder of its platform and run, and its `Run`
// read from the log: a Linux job by the Linux host's builder, a darwin job by the Mac's.
#[tokio::test(flavor = "multi_thread")]
async fn each_builder_takes_the_jobs_of_its_platform() {
    let locket = Locket::new(&[("a", Platform::CURRENT), ("mac", MAC)]).await;
    locket.boot("a", locket.config("a", true, &["builder"]));
    locket.boot("mac", locket.config("mac", false, &["builder"]));
    locket.start().await;
    let _builders = [locket.hosts["a"].builder(), locket.hosts["mac"].builder()];
    let configs = BTreeMap::from([
        ("a", locket.config("a", true, &["builder"])),
        ("mac", locket.config("mac", false, &["builder"])),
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
    let finished = |runs: &[log::Record<Run>], job| {
        runs.iter()
            .find(|run| {
                run.payload.job == job && matches!(run.payload.state, State::Finished { .. })
            })
            .cloned()
    };
    let runs = async {
        loop {
            let runs = locket.records::<Run>().await;
            if jobs.values().all(|job| finished(&runs, *job).is_some()) {
                return runs;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let runs = tokio::time::timeout(daemon::test_utils::WAIT, runs).await;
    let runs = runs.expect("both jobs run");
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

// Naming another host first in `store` hands the log over to it: once the locket has converged,
// the old store host stopped, the log still takes the operator's records and the new one's hosts
// converge again.
#[tokio::test(flavor = "multi_thread")]
async fn the_log_is_handed_over_to_a_newly_named_first_store_host() {
    let locket = Locket::new(&[("a", Platform::CURRENT), ("b", Platform::CURRENT)]).await;
    locket.boot("a", locket.config("a", true, &["builder"]));
    locket.boot("b", locket.config("b", false, &["builder"]));
    locket.start().await;
    let _builders = [locket.hosts["a"].builder(), locket.hosts["b"].builder()];
    let units = [("a", "builder"), ("b", "builder")];
    let configs = BTreeMap::from([
        ("a", locket.config("a", true, &["builder"])),
        ("b", locket.config("b", false, &["builder"])),
    ]);
    locket.deploy(&["a"], &units, &configs).await;
    locket.converged().await;

    let configs = BTreeMap::from([
        ("a", locket.config("a", false, &["builder"])),
        ("b", locket.config("b", true, &["builder"])),
    ]);
    locket.deploy(&["b", "a"], &units, &configs).await;
    locket.converged().await;

    locket.hosts["a"].stop().await;
    let configs = BTreeMap::from([
        ("a", locket.config("a", false, &["builder"])),
        ("b", locket.config("b", true, &["builder", "other"])),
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
