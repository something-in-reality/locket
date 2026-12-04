use std::time::Duration;

use std::collections::BTreeMap;

use client::blob;
use client::control::{Build, Grant};
use client::log::Offset;
use client::test_utils::Locket;

use super::*;

/// The longest the test waits for the builder.
const WAIT: Duration = Duration::from_secs(30);

// A builder that starts holding a job, as one does that ended before the log took the job's
// `Finished` run, finishes it once: here failed, as its `.drv` closure no provider serves, as
// when its submitter has gone. It then takes and builds the next job, whose closure its
// submitter serves, finishes it once, and keeps the run's log and output under `control::RUNS`.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_job_no_provider_serves_fails_and_the_next_is_built() {
    let dir = tempfile::tempdir().expect("a directory");
    let locket = Locket::new().await;
    let (unit, credential) = locket.unit("builder", Grant::default());
    let host = unit.host;
    let declared = locket.declare([unit]).await;
    // The same topology, with a build of the builder's host on this platform, which the builder
    // takes as its own.
    let system: StorePath = format!("/nix/store/{}-system", "s".repeat(32))
        .parse()
        .expect("a path");
    let drv: StorePath = format!("{system}.drv").parse().expect("a path");
    let build = Build {
        derivation: nix::test_utils::derivation(drv, system),
        closure: closure::from_hash(iroh_blobs::Hash::new(b"system")),
        platform: Platform::CURRENT,
    };
    let builds = BTreeMap::from([(host, build)]);
    let declaration = Declaration::new(declared.topology().clone(), builds).expect("a declaration");
    let appended = locket
        .log()
        .writer()
        .commit(Batch::new().put(&declaration))
        .await;
    appended.expect("the declaration");
    let client = Client::builder(credential).loopback(locket.network());
    let client = client.connect().await.expect("the builder's client");

    let submitted = nix::test_utils::Store::serve(&dir.path().join("submitted.socket"));
    let mut daemon = Daemon::connect(submitted.socket())
        .await
        .expect("the daemon");
    let served = blob::Store::memory(locket.operator());
    let _router = locket
        .operator()
        .router()
        .accept(blob::ALPN, served.clone())
        .spawn();
    let unserved = blob::Store::memory(locket.operator());
    let mut targets = Vec::new();
    let mut held = Vec::new();
    for (store, name) in [(&unserved, "gone"), (&served, "next")] {
        let derivation = submitted.derivation::<StorePath>(name, Ok(name.to_owned()));
        let added = closure::add(store, derivation.drv_path(), &mut daemon).await;
        let (closure, tag) = added.expect("the closure");
        targets.push(Target {
            derivation,
            closure,
        });
        held.push(tag);
    }
    let mut jobs = Vec::new();
    for target in &targets {
        let job = Job::Submitted {
            platform: Platform::CURRENT,
            targets: vec![target.clone()],
        };
        let committed = locket.log().writer().commit(Batch::new().put(&job)).await;
        jobs.push(committed.expect("the job").start);
    }
    let taken = Run {
        job: jobs[0],
        state: State::Taken,
    };
    let committed = client.log().writer().commit(Batch::new().put(&taken)).await;
    committed.expect("the take");

    let built = nix::test_utils::Store::serve(&dir.path().join("built.socket"));
    let builder = Builder::new(client.clone(), dir.path().join("jobs")).nix(built.socket());
    let running = tokio::spawn(async move { builder.run().await });

    let mut runs = locket.log().fold(Runs::insert).await.expect("the fold");
    let finished = |runs: &Runs, job: Offset| {
        let taken = runs.get(job)?;
        taken.finished.as_ref().map(|run| run.payload.state.clone())
    };
    let waited = runs.wait_for(|runs| finished(runs, jobs[1]).is_some());
    let waited = tokio::time::timeout(WAIT, waited).await;
    waited.expect("the next job finished").expect("the fold");
    let (gone, next) = {
        let runs = runs.borrow();
        (finished(&runs, jobs[0]), finished(&runs, jobs[1]))
    };
    assert!(
        matches!(gone, Some(State::Finished { result: Err(_), .. })),
        "{gone:?}"
    );
    let Some(State::Finished {
        log,
        result: Ok(closures),
    }) = next
    else {
        panic!("expected the next job built: {next:?}");
    };
    assert_eq!(built.built(), [targets[1].derivation.out_path().clone()]);

    let kept = async {
        loop {
            let tagged = client.blobs().tagged(&control::RUNS).await;
            let tagged = tagged.expect("the tags");
            if tagged.contains(&closure::content(closures[0]))
                && tagged.contains(&HashAndFormat::raw(log))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(WAIT, kept)
        .await
        .expect("the run's blobs kept");
    running.abort();
    let records = locket
        .log()
        .fold(Vec::<Record<Run>>::push)
        .await
        .expect("the fold");
    let records = records.borrow();
    for job in jobs {
        let finished = records.iter().filter(|record| {
            record.payload.job == job && matches!(record.payload.state, State::Finished { .. })
        });
        assert_eq!(finished.count(), 1, "job {job}");
    }
}
