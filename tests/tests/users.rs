//! The calls of a host's users, which its kernel makes for the programs that run as them: a user
//! calls what a component exports, from a host that has them.

use std::assert_matches;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use kernel::Message;
use schema::test::{CLOUD, GUEST, LAPTOP};
use tests::guests::prover::Prove;
use tests::guests::prover::bindings::verify::prover::prover::Workload;
use tests::{PLAIN, Sim, each_seed, kernel, locket, with_apps};

/// Starts the canonical locket with the app `prover` on `guest`, and hands each host a declaration
/// that gives the laptop the user `alice`.
async fn started() -> Sim {
    let sim = Sim::builder(with_apps(locket(), &[("prover", GUEST)]))
        .app("github:test/prover", "prover", PLAIN)
        .start()
        .await;
    let handed = sim.edited(|declaration| {
        declaration.serial += 1;
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        laptop.users.insert("alice".parse().expect("a user"));
    });
    for host in [LAPTOP, GUEST, CLOUD] {
        let taken = sim.operator().call(&kernel(host), handed.clone()).await;
        assert_matches!(taken, Ok(_));
    }
    sim
}

/// Returns a `prove` over `chunks` of a workload.
fn prove(chunks: usize) -> Message<Prove> {
    let workload = Workload {
        name: "workload".to_owned(),
        steps: 1,
        tags: Vec::new(),
        seed: None,
    };
    let input = (0..chunks).map(|_| Ok(Bytes::from_static(&[7; 1 << 10])));
    Message {
        value: Prove { workload },
        streams: vec![stream::iter(input).boxed()],
    }
}

#[test]
fn a_user_calls_a_component_of_another_host_with_streams_both_ways() {
    each_seed(async || {
        let sim = started().await;
        let alice = sim.user("alice", &LAPTOP);
        for host in [Some(&GUEST), None] {
            let mut proved = alice.request(host, prove(100)).await.expect("a proof");
            let transcript = proved.streams.pop().expect("a transcript");
            let chunks: Vec<_> = transcript.collect().await;
            assert!(!chunks.is_empty() && chunks.iter().all(Result::is_ok));
        }
    });
}

#[test]
fn a_user_calls_from_a_host_that_has_them_alone() {
    each_seed(async || {
        let sim = started().await;
        for (name, host, reason) in [
            ("bob", LAPTOP, "`laptop` has no user `bob`"),
            ("root", LAPTOP, "`laptop` has no user `root`"),
            ("alice", GUEST, "`guest` has no user `alice`"),
        ] {
            let user = sim.user(name, &host);
            let refused = user.request(Some(&GUEST), prove(1)).await.map(drop);
            assert_matches!(refused, Err(schema::Error::Reject(refused)) if refused.contains(reason));
        }
        let alice = sim.user("alice", &LAPTOP);
        let absent = alice.request(Some(&CLOUD), prove(1)).await.map(drop);
        assert_matches!(absent, Err(schema::Error::Reject(_)));
    });
}
