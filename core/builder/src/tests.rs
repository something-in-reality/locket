use std::collections::BTreeMap;
use std::time::Duration;

use client::blob;
use client::control::{Build, Closure, Folds, Grant, Phase, Progresses, Stage};
use client::identity::{Host, Id};
use client::log::Offset;
use client::test_utils::Locket;
use nix::Derivation;
use nix::test_utils::Store;

use super::*;

/// The longest the test waits for the builder.
const WAIT: Duration = Duration::from_secs(30);

/// Returns a locket whose newest `Declaration` names the unit `builder` and builds the system of
/// `derivation` for the unit's host on this platform, the builder's client, and that host.
async fn declared(derivation: &Derivation<StorePath>) -> (Locket, Client, Id<Host>) {
    let locket = Locket::new().await;
    let (unit, credential) = locket.unit("builder", Grant::default());
    let host = unit.host;
    let declared = locket.declare([unit]).await;
    let (drv_path, out_path) = (derivation.drv_path(), derivation.out_path());
    let build = Build {
        derivation: nix::test_utils::derivation(drv_path.clone(), out_path.clone()),
        closure: Closure::from(iroh_blobs::Hash::new(b"system")),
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
    (locket, client, host)
}

/// Returns the target building `derivation`, its `.drv` closure added from `submitted` to `store`
/// and held by the tag returned beside it.
async fn target(
    submitted: &Store,
    store: &blob::Store,
    derivation: Derivation<StorePath>,
) -> (Target, TempTag) {
    let mut daemon = Daemon::connect(submitted.socket())
        .await
        .expect("the daemon");
    let added = closure::add(store, derivation.drv_path(), &mut daemon).await;
    let (closure, tag) = added.expect("the closure");
    let target = Target {
        derivation,
        closure,
    };
    (target, tag)
}

/// Submits a job of `targets` on this platform to `locket`'s log, and returns its offset.
async fn submit(locket: &Locket, targets: Vec<Target>) -> Offset {
    let job = Job::Submitted {
        platform: Platform::CURRENT,
        targets,
    };
    let committed = locket.log().writer().commit(Batch::new().put(&job)).await;
    committed.expect("the job").start
}

/// Returns once `runs` holds what `f` asks, or panics after [`WAIT`].
async fn runs_hold(runs: &mut watch::Receiver<Runs>, f: impl FnMut(&Runs) -> bool) {
    let held = tokio::time::timeout(WAIT, runs.wait_for(f)).await;
    held.expect("the runs in time").expect("the fold");
}

// A builder that starts holding a job, as one does that ended before the log took the job's
// `Finished` run, finishes it once: here failed, as its `.drv` closure no provider serves, as
// when its submitter has gone. It then takes and builds the next job, whose closure its
// submitter serves, finishes it once, and holds the run's log and output for the store hosts to
// fetch.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_job_no_provider_serves_fails_and_the_next_is_built() {
    let dir = tempfile::tempdir().expect("a directory");
    let submitted = Store::serve(&dir.path().join("submitted.socket"));
    let system: StorePath = format!("/nix/store/{}-system", "s".repeat(32))
        .parse()
        .expect("a path");
    let drv: StorePath = format!("{system}.drv").parse().expect("a path");
    let (locket, client, _) = declared(&nix::test_utils::derivation(drv, system)).await;
    let served = blob::Store::memory(locket.operator());
    let _router = (locket.operator().router())
        .accept(blob::ALPN, served.clone())
        .spawn();
    let unserved = blob::Store::memory(locket.operator());
    let mut targets = Vec::new();
    let mut held = Vec::new();
    for (store, name) in [(&unserved, "gone"), (&served, "next")] {
        let derivation = submitted.derivation(name, Ok(name.to_owned()));
        let (target, tag) = target(&submitted, store, derivation).await;
        targets.push(target);
        held.push(tag);
    }
    let mut jobs = Vec::new();
    for target in &targets {
        jobs.push(submit(&locket, vec![target.clone()]).await);
    }
    let taken = Run {
        job: jobs[0],
        state: State::Taken,
    };
    let committed = client.log().writer().commit(Batch::new().put(&taken)).await;
    committed.expect("the take");

    let built = Store::serve(&dir.path().join("built.socket"));
    let builder = Builder::new(client.clone(), dir.path().join("jobs"), NonZeroUsize::MIN);
    let builder = builder.nix(built.socket());
    let running = tokio::spawn(async move { builder.run().await });

    let mut runs = locket.log().fold(Runs::insert).await.expect("the fold");
    let finished = |runs: &Runs, job: Offset| {
        let taken = runs.get(job)?;
        taken.finished.as_ref().map(|run| run.payload.state.clone())
    };
    runs_hold(&mut runs, |runs| finished(runs, jobs[1]).is_some()).await;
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

    for hash in [closures[0].content().hash, log] {
        let held = client.blobs().blobs().has(hash).await;
        assert!(held.expect("the store answers"), "{hash} not held");
    }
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

// While a builder builds a host's system, a follower of the log sees how far the build has come,
// nix's count of its derivations built and its newest log line, before the run finishes.
#[tokio::test(flavor = "multi_thread")]
async fn a_follower_sees_a_running_builds_progress() {
    let dir = tempfile::tempdir().expect("a directory");
    let submitted = Store::serve(&dir.path().join("submitted.socket"));
    let derivation = submitted.derivation("system", Ok("built".to_owned()));
    let (locket, client, host) = declared(&derivation).await;
    let served = blob::Store::memory(locket.operator());
    let _router = (locket.operator().router())
        .accept(blob::ALPN, served.clone())
        .spawn();
    let (target, _held) = target(&submitted, &served, derivation.clone()).await;
    let job = submit(&locket, vec![target]).await;

    let built = Store::serve(&dir.path().join("built.socket"));
    built.pause();
    let builder = Builder::new(client, dir.path().join("jobs"), NonZeroUsize::MIN);
    let builder = builder.nix(built.socket());
    let running = tokio::spawn(async move { builder.run().await });

    let mut folds = Folds::fold(locket.log()).await.expect("the folds");
    let progresses = Progresses::default();
    let line = format!("building '{}'", derivation.drv_path());
    let reported = folds.wait_for(|folds| {
        let built = matches!(
            folds.build(host),
            Some(job::Building::Running { line: Some(reported), .. }) if reported == line
        );
        built && folds.progress(&progresses, host).is_some()
    });
    let reported = tokio::time::timeout(WAIT, reported).await;
    reported.expect("the progress in time").expect("the folds");
    {
        let folds = folds.borrow();
        let progress = folds.progress(&progresses, host).expect("the progress");
        assert_eq!(progress.stage, Stage::Build);
        assert_eq!(progress.counts, Some(Counts { done: 0, total: 1 }));
        assert_eq!(folds.phase(host), Some(Phase::Building));
    }

    built.resume();
    let mut runs = locket.log().fold(Runs::insert).await.expect("the fold");
    runs_hold(&mut runs, |runs| {
        runs.get(job).is_some_and(|taken| taken.finished.is_some())
    })
    .await;
    running.abort();
}

// A builder whose bound allows two jobs runs two open jobs of its platform at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_builder_runs_open_jobs_at_once_up_to_its_bound() {
    let dir = tempfile::tempdir().expect("a directory");
    let submitted = Store::serve(&dir.path().join("submitted.socket"));
    let system = submitted.derivation("system", Ok("system".to_owned()));
    let (locket, client, _) = declared(&system).await;
    let served = blob::Store::memory(locket.operator());
    let _router = (locket.operator().router())
        .accept(blob::ALPN, served.clone())
        .spawn();
    let mut jobs = Vec::new();
    let mut held = Vec::new();
    for name in ["one", "two"] {
        let derivation = submitted.derivation(name, Ok(name.to_owned()));
        let (target, tag) = target(&submitted, &served, derivation).await;
        jobs.push(submit(&locket, vec![target]).await);
        held.push(tag);
    }

    let built = Store::serve(&dir.path().join("built.socket"));
    built.pause();
    let two = NonZeroUsize::new(2).expect("two");
    let builder = Builder::new(client, dir.path().join("jobs"), two).nix(built.socket());
    let running = tokio::spawn(async move { builder.run().await });

    let mut runs = locket.log().fold(Runs::insert).await.expect("the fold");
    let building =
        |runs: &Runs, job: Offset| runs.get(job).is_some_and(|taken| taken.progress.is_some());
    runs_hold(&mut runs, |runs| {
        jobs.iter().all(|job| building(runs, *job))
    })
    .await;

    built.resume();
    runs_hold(&mut runs, |runs| {
        let finished = |job: &Offset| runs.get(*job).is_some_and(|taken| taken.finished.is_some());
        jobs.iter().all(finished)
    })
    .await;
    assert_eq!(built.built().len(), 2);
    running.abort();
}
