//! The failures of a host's units: `nixos` publishes each on `locket.failure.v1`, with its reason.

use schema::Event as _;
use schema::service::Failure;
use schema::test::GUEST;
use tests::{Sim, Verb, each_seed, locket};

/// The unit that fails.
const SYNC: &str = "sync.service";

/// What it writes first.
const FULL: &str = "No space left on device";

/// `locket status`.
const STATUS: Verb = Verb::Status {
    locket: None,
    long: false,
    watch: false,
};

/// Returns every failure published, in order.
async fn published(sim: &Sim) -> Vec<Failure> {
    let records = sim.records(&Failure::TOPIC).await.into_iter();
    let failures = records.filter_map(|record| record.decode::<Failure>().ok()?.value);
    failures.collect()
}

/// Returns the failures published, once there are `count`.
async fn until(sim: &Sim, count: usize) -> Vec<Failure> {
    let reached = async || {
        let failures = published(sim).await;
        (failures.len() >= count).then_some(failures)
    };
    sim.until(reached).await
}

#[test]
fn a_unit_that_fails_is_published_with_its_reason() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let machine = sim.host(&GUEST).machine();
        machine.fail_unit(SYNC, "exit-code", FULL);
        let failures = until(&sim, 1).await;
        let expected = Failure {
            host: GUEST,
            unit: SYNC.to_owned(),
            result: "exit-code".to_owned(),
            times: 1,
            lines: FULL.to_owned(),
            cursor: "0".to_owned(),
        };
        assert_eq!(failures, [expected]);
    });
}

#[test]
fn status_shows_a_unit_that_failed_and_why() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let machine = sim.host(&GUEST).machine();
        machine.fail_unit(SYNC, "exit-code", &format!("starting\n{FULL}"));
        until(&sim, 1).await;
        let shown = sim.run(STATUS).await;
        let line = (shown.text.lines())
            .find(|line| line.contains(SYNC))
            .expect("a line for the unit");
        assert!(line.starts_with("guest: sync.service failed at "), "{line}");
        assert!(line.ends_with(&format!(" (exit-code): {FULL}")), "{line}");
    });
}

#[test]
fn a_unit_that_keeps_failing_is_one_event_in_each_period_with_its_count() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let machine = sim.host(&GUEST).machine();
        for attempt in 0..5 {
            machine.fail_unit(SYNC, "exit-code", &format!("attempt {attempt}"));
        }
        let failures = until(&sim, 1).await;
        let [failure] = &failures[..] else {
            panic!("one event: {failures:?}");
        };
        assert_eq!((failure.times, failure.lines.as_str()), (5, "attempt 4"));
    });
}

#[test]
fn a_host_that_boots_again_publishes_only_what_failed_since() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let machine = sim.host(&GUEST).machine();
        machine.fail_unit(SYNC, "exit-code", FULL);
        until(&sim, 1).await;
        machine.boot().await.expect("the machine boots");
        machine.fail_unit(SYNC, "timeout", "still waiting");
        let failures = until(&sim, 2).await;
        let results: Vec<&str> = (failures.iter())
            .map(|failure| failure.result.as_str())
            .collect();
        assert_eq!(results, ["exit-code", "timeout"]);
    });
}
