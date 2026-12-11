//! The kernel's promises: every request has a principal that cannot be forged, a component that
//! fails is restarted, and a host runs exactly what the newest signed declaration states.

use std::assert_matches;
use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;
use identity::EndpointId;
use kernel::Message;
use locket_test::guests::test::probe::probe::{Fold, WriteStderr};
use locket_test::guests::verify::prover::prover::{Check, Proof, Prove, Workload};
use locket_test::{LOCKET, Sim, seeds};
use log::Start;
use schema::certificate::{self, Certificate};
use schema::declaration::{Component, Grants, Mode, Platform, Signed, Source};
use schema::kernel::{Declare, Declared, Diagnostic, Ended, State, Status};
use schema::log::Table;
use schema::native;
use schema::nix::Stage;
use schema::test::{CLOUD, GUEST, LAPTOP};
use schema::{Event as _, Name, Placement, Principal};

/// The canonical locket's hosts, as `LOCKET` states them.
const HOSTS: [Name; 3] = [LAPTOP, GUEST, CLOUD];

/// The kernel, a native component of every host.
const KERNEL: Name = Name::from_static(native::KERNEL);

/// The directory the guest `run` appends a line to at each run and reads how to end from, as
/// `kernel/guests/run` states.
const DATA: &str = "/data";

/// What the guest `prover`'s `check` writes to standard error as it traps on a proof of no
/// digest: its assertion's message, as `kernel/guests/prover` states it.
const TRAPPED: &str = "a proof has a digest";

/// The bytes a stream's chunk carries at most, as the guests read them.
const CHUNK: usize = 64 << 10;

/// Returns `check` of a proof of `digest`, which holds where `digest` is not empty.
fn check(digest: &[u8]) -> Check {
    Check {
        proof: Proof {
            digest: digest.to_vec(),
            took: 1,
        },
    }
}

/// Returns `prove` of a workload tagged `tags`, over `input`.
fn prove(tags: &[&str], input: Vec<schema::Result<Bytes>>) -> Message<Prove> {
    let workload = Workload {
        name: "workload".to_owned(),
        steps: 1,
        tags: tags.iter().map(|&tag| tag.to_owned()).collect(),
        seed: None,
    };
    Message {
        value: Prove { workload },
        streams: vec![Box::pin(stream::iter(input))],
    }
}

/// Returns `prove` of a workload tagged `stall` over an input that never ends: held until the
/// instance ends.
fn stalled() -> Message<Prove> {
    let mut held = prove(&["stall"], Vec::new());
    held.streams = vec![Box::pin(stream::pending())];
    held
}

/// Starts the canonical locket, and places the guest `prover` on `guest`.
async fn started() -> (Sim, Placement) {
    let sim = Sim::builder(LOCKET).start().await;
    let prover = sim.place("prover", sim.guest("prover", &[GUEST])).await;
    (sim, prover)
}

#[tokio::test(start_paused = true)]
async fn a_sender_is_admitted_only_where_placed_on_its_host() {
    let (sim, prover) = started().await;
    let verifier = sim.place("verifier", sim.guest("site", &[CLOUD])).await;
    let elsewhere = Placement {
        host: GUEST,
        ..verifier.clone()
    };
    let placed = sim
        .request_as(&verifier, &prover.component, Some(&GUEST), check(b"x"))
        .await;
    assert_matches!(placed, Ok(Message { value: true, .. }));
    let unplaced = sim
        .request_as(&elsewhere, &prover.component, None, check(b"x"))
        .await;
    assert_matches!(unplaced, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_is_no_member_is_refused_at_the_connection() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let stranger = sim.stranger().await;
        let mut declaration = sim.declaration();
        declaration.serial += 1;
        for host in HOSTS {
            let hand = Declare {
                signed: sim.sign(&declaration),
            };
            let handed = stranger
                .request::<Declare>(&KERNEL, Some(&host), &KERNEL, hand)
                .await;
            assert_matches!(handed, Err(schema::Error::Retry(_)));
            assert_eq!(
                sim.kernel(&host).status().serial,
                Some(declaration.serial - 1)
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_is_no_member_is_refused_at_the_connection_on_iroh() {
    let sim = Sim::builder(LOCKET).iroh().start().await;
    let stranger = sim.stranger().await;
    let sent = stranger
        .request::<Declared>(&KERNEL, Some(&GUEST), &KERNEL, Declared)
        .await;
    assert_matches!(sent, Err(schema::Error::Retry(_)));
    let member = sim.kernel(&CLOUD);
    let sent = member
        .request::<Declared>(&KERNEL, Some(&GUEST), &KERNEL, Declared)
        .await;
    assert_matches!(sent, Ok(_));
}

#[tokio::test(start_paused = true)]
async fn a_declaration_is_handed_by_a_member_and_admitted_by_its_signature() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let member = sim.kernel(&GUEST);
        let mut declaration = sim.declaration();
        declaration.serial += 1;
        for host in HOSTS {
            let hand = Declare {
                signed: sim.sign(&declaration),
            };
            let handed = member
                .request::<Declare>(&KERNEL, Some(&host), &KERNEL, hand)
                .await;
            assert_matches!(handed, Ok(_));
            assert_eq!(sim.kernel(&host).status().serial, Some(declaration.serial));
        }
        declaration.serial += 1;
        let forge = Declare {
            signed: sim.forge(&declaration),
        };
        let forged = member
            .request::<Declare>(&KERNEL, Some(&CLOUD), &KERNEL, forge)
            .await;
        assert_matches!(forged, Err(schema::Error::Reject(_)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_host_with_no_declaration_takes_one_from_the_lockets_key_alone() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let declaration = sim.declaration();
        sim.lose(&CLOUD).await;
        let hand = || Declare {
            signed: sim.sign(&declaration),
        };
        let member = sim.kernel(&GUEST);
        let handed = member
            .request::<Declare>(&KERNEL, Some(&CLOUD), &KERNEL, hand())
            .await;
        assert_matches!(handed, Err(schema::Error::Retry(_)));
        assert_eq!(sim.kernel(&CLOUD).status().serial, None);
        let handed = sim.request::<Declare>(&KERNEL, Some(&CLOUD), hand()).await;
        assert_matches!(handed, Ok(_));
        assert_eq!(sim.kernel(&CLOUD).status().serial, Some(declaration.serial));
    }
}

#[tokio::test(start_paused = true)]
async fn the_operator_is_whoever_holds_the_lockets_key() {
    let (sim, _) = started().await;
    for host in HOSTS {
        assert_matches!(sim.request(&KERNEL, Some(&host), Declared).await, Ok(_));
    }
    let records = sim.records(&Signed::TOPIC).await;
    let authors: Vec<Principal> = records.into_iter().map(|record| record.author).collect();
    assert_eq!(authors, [Principal::Operator, Principal::Operator]);
}

#[tokio::test(start_paused = true)]
async fn a_trapped_instance_is_restarted_with_doubling_backoff() {
    let (sim, _) = started().await;
    let data = BTreeMap::from([(DATA.to_owned(), Mode::Write)]);
    let grants = Grants {
        filesystem: data,
        ..Grants::default()
    };
    let run = sim
        .place(
            "run",
            Component {
                grants,
                ..sim.guest("run", &[GUEST])
            },
        )
        .await;
    std::fs::write(sim.root(&GUEST).join("data/exit"), "trap").expect("the exit is written");
    sim.reboot(&GUEST).await;
    let state = sim
        .state(&run, |state| matches!(state, State::Restarting(_)))
        .await;
    assert_matches!(state, State::Restarting(Ended::Trap(_)));
    let runs = || std::fs::read_to_string(sim.root(&GUEST).join("data/runs")).unwrap_or_default();
    let mut starts = Vec::new();
    for count in 2..=10 {
        sim.until(async || (runs().lines().count() >= count).then_some(()))
            .await;
        starts.push(tokio::time::Instant::now());
    }
    let waits = starts
        .windows(2)
        .map(|two| (two[1] - two[0]).as_secs_f64().round());
    assert_eq!(
        waits.collect::<Vec<_>>(),
        [1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 60.0, 60.0]
    );
}

#[tokio::test(start_paused = true)]
async fn requests_in_flight_at_a_trap_are_answered_retry() {
    let (sim, prover) = started().await;
    let held = sim.request::<Prove>(&prover.component, Some(&prover.host), stalled());
    let trap = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        sim.request(&prover.component, Some(&GUEST), check(b""))
            .await
    };
    let (held, _) = tokio::join!(held, trap);
    assert_matches!(held, Err(schema::Error::Retry(_)));
}

#[tokio::test(start_paused = true)]
async fn a_run_that_returns_an_error_is_restarted() {
    let (sim, _) = started().await;
    let data = BTreeMap::from([(DATA.to_owned(), Mode::Write)]);
    let grants = Grants {
        filesystem: data,
        ..Grants::default()
    };
    let run = sim
        .place(
            "run",
            Component {
                grants,
                ..sim.guest("run", &[GUEST])
            },
        )
        .await;
    std::fs::write(sim.root(&GUEST).join("data/exit"), "err").expect("the exit is written");
    sim.reboot(&GUEST).await;
    let state = sim
        .state(&run, |state| matches!(state, State::Restarting(_)))
        .await;
    assert_matches!(state, State::Restarting(Ended::Trap(_)));
    let runs = || std::fs::read_to_string(sim.root(&GUEST).join("data/runs")).unwrap_or_default();
    sim.until(async || (runs().lines().count() >= 3).then_some(()))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_component_whose_file_is_absent_is_missing() {
    let (sim, prover) = started().await;
    let built = sim.declaration().components[&prover.component]
        .built()
        .cloned();
    let path = built.expect("the prover is built").path;
    sim.declare(|declaration| {
        let stated = declaration.components.get_mut(&prover.component);
        stated.expect("the prover is placed").hosts.push(CLOUD);
    })
    .await;
    let on_cloud = Placement {
        host: CLOUD,
        ..prover.clone()
    };
    let missing = sim
        .state(&on_cloud, |state| matches!(state, State::Missing { .. }))
        .await;
    let file = sim
        .root(&CLOUD)
        .join(path.0.trim_start_matches('/'))
        .join(schema::declaration::WASM);
    assert_eq!(
        missing,
        State::Missing {
            file: file.display().to_string()
        }
    );
    sim.place("prover", sim.guest("prover", &[GUEST, CLOUD]))
        .await;
    sim.state(&on_cloud, |state| *state == State::Running).await;
}

#[tokio::test(start_paused = true)]
async fn a_changed_component_is_replaced_once_its_replacement_runs() {
    let (sim, prover) = started().await;
    let web = sim.place("web", sim.guest("web", &[CLOUD])).await;
    let new = sim.declaration().components[&web.component].clone();
    sim.declare(|declaration| {
        let stated = declaration.components.get_mut(&prover.component);
        let stated = stated.expect("the prover is placed");
        (stated.source, stated.world) = (new.source, new.world);
    })
    .await;
    let replacing = sim.state(&prover, |state| *state != State::Running).await;
    assert_eq!(replacing, State::Replacing(None));
    let old = sim
        .request(&prover.component, Some(&GUEST), check(b"x"))
        .await;
    assert_matches!(old, Ok(Message { value: true, .. }));
    sim.place("web", sim.guest("web", &[CLOUD, GUEST])).await;
    sim.state(&prover, |state| *state == State::Running).await;
    let new = sim
        .request(&prover.component, Some(&GUEST), check(b"x"))
        .await;
    assert_matches!(new, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn a_replacement_that_fails_leaves_the_old_serving() {
    let (sim, prover) = started().await;
    let broken = schema::test::built("broken", Platform::Aarch64Linux);
    sim.install(&broken, b"no component", &[GUEST]);
    sim.declare(|declaration| {
        let stated = declaration.components.get_mut(&prover.component);
        stated.expect("the prover is placed").source = Source::Store(broken);
    })
    .await;
    let failed = sim
        .state(&prover, |state| matches!(state, State::Replacing(Some(_))))
        .await;
    assert_matches!(failed, State::Replacing(Some(Ended::Compile(_))));
    let old = sim
        .request(&prover.component, Some(&GUEST), check(b"x"))
        .await;
    assert_matches!(old, Ok(Message { value: true, .. }));
}

#[tokio::test(start_paused = true)]
async fn a_host_applies_a_newer_declaration_the_locket_signed() {
    let (sim, _) = started().await;
    let mut declaration = sim.declaration();
    declaration.serial += 1;
    sim.hand(sim.sign(&declaration)).await;
    for host in HOSTS {
        assert_eq!(sim.kernel(&host).status().serial, Some(declaration.serial));
    }
}

#[tokio::test(start_paused = true)]
async fn a_forged_declaration_is_refused() {
    let (sim, _) = started().await;
    let kept = sim.kernel(&GUEST).declaration();
    let mut declaration = sim.declaration();
    declaration.serial += 1;
    let forged = sim.kernel(&GUEST).declare(sim.forge(&declaration));
    assert_matches!(forged, Err(schema::Error::Reject(_)));
    assert_eq!(sim.kernel(&GUEST).declaration(), kept);
}

#[tokio::test(start_paused = true)]
async fn a_declaration_not_above_the_kept_serial_is_refused() {
    let (sim, _) = started().await;
    let mut older = sim.declaration();
    older.serial -= 1;
    let refused = sim.kernel(&GUEST).declare(sim.sign(&older));
    assert_matches!(refused, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn the_kept_declaration_handed_again_changes_nothing() {
    let (sim, _) = started().await;
    let status = sim.kernel(&GUEST).status();
    let kept = sim.sign(&sim.declaration());
    assert_eq!(sim.kernel(&GUEST).declare(kept), Ok(()));
    assert_eq!(sim.kernel(&GUEST).status(), status);
}

#[tokio::test(start_paused = true)]
async fn a_host_applies_a_declaration_published_on_the_log() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let mut declaration = sim.declaration();
        declaration.serial += 1;
        sim.publish(sim.sign(&declaration)).await;
        let serial = Some(declaration.serial);
        for host in HOSTS {
            let applied = async || (sim.kernel(&host).status().serial == serial).then_some(());
            sim.until(applied).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_host_starts_from_its_kept_declaration_without_the_log() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let prover = sim.place("prover", sim.guest("prover", &[GUEST])).await;
        let kept = sim
            .kernel(&GUEST)
            .declaration()
            .expect("a declaration is kept");
        sim.stop(&CLOUD).await;
        sim.reboot(&GUEST).await;
        assert_eq!(sim.kernel(&GUEST).declaration(), Some(kept.clone()));
        sim.state(&prover, |state| *state == State::Running).await;
        assert_eq!(
            sim.kernel(&GUEST).status(),
            Status {
                addresses: sim.addresses(&GUEST),
                ..schema::test::status(&kept, &GUEST)
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_host_runs_only_the_components_placed_on_it() {
    let (sim, prover) = started().await;
    sim.declare(|declaration| {
        declaration.components.remove(&prover.component);
    })
    .await;
    let status = Status {
        addresses: sim.addresses(&GUEST),
        ..schema::test::status(&sim.declaration(), &GUEST)
    };
    assert_eq!(sim.kernel(&GUEST).status(), status);
    let removed = sim
        .request(&prover.component, Some(&GUEST), check(b"x"))
        .await;
    assert_matches!(removed, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn the_kernel_answers_the_declaration_it_keeps() {
    let (sim, _) = started().await;
    let declared = sim.request(&KERNEL, Some(&GUEST), Declared).await;
    let declared = declared.expect("the kernel answers").value;
    assert_eq!(declared, Some(sim.sign(&sim.declaration())));
}

#[tokio::test(start_paused = true)]
async fn a_status_event_is_published_at_each_change() {
    let (sim, prover) = started().await;
    sim.declare(|declaration| {
        declaration.components.remove(&prover.component);
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let statuses = HOSTS.map(|host| (host.clone(), sim.kernel(&host).status()));
    assert_eq!(sim.table::<Status>().await, BTreeMap::from(statuses));
}

#[tokio::test(start_paused = true)]
async fn a_line_on_standard_error_is_a_diagnostic() {
    let (sim, prover) = started().await;
    let _trapped = sim
        .request(&prover.component, Some(&GUEST), check(b""))
        .await;
    let line = Diagnostic {
        host: GUEST,
        component: prover.component,
        line: TRAPPED.to_owned(),
        lost: 0,
    };
    sim.until(async || {
        sim.events::<Diagnostic>()
            .await
            .contains(&line)
            .then_some(())
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn lines_written_faster_than_the_log_takes_them_are_lost_and_counted_in_the_next_diagnostic()
{
    let sim = Sim::builder(LOCKET).start().await;
    let probe = sim.place("probe", sim.guest("probe", &[GUEST])).await;
    let written = 1024;
    let flood = WriteStderr {
        lines: (0..written).map(|line| line.to_string()).collect(),
    };
    assert_eq!(sim.call(&probe, flood).await, Ok(()));
    tokio::time::sleep(Duration::from_secs(60)).await;
    let last = WriteStderr {
        lines: vec!["last".to_owned()],
    };
    assert_eq!(sim.call(&probe, last).await, Ok(()));
    let lines = sim
        .until(async || {
            let lines = sim.events::<Diagnostic>().await.into_iter();
            let lines: Vec<Diagnostic> = lines
                .filter(|line| line.host == GUEST && line.component == probe.component)
                .collect();
            lines
                .iter()
                .any(|line| line.line == "last")
                .then_some(lines)
        })
        .await;
    let lost: u64 = lines.iter().map(|line| line.lost).sum();
    assert!(lost > 0, "a flood of {written} lines loses some");
    let taken = u64::try_from(lines.len()).expect("a count");
    assert_eq!(taken + lost, written + 1);
}

#[tokio::test(start_paused = true)]
async fn a_log_store_that_does_not_open_is_not_running_until_it_opens() {
    let sim = Sim::builder(LOCKET).start().await;
    let store = sim.directories(&GUEST).state.join(native::LOG);
    drop(std::fs::remove_dir_all(&store));
    std::fs::write(&store, b"").expect("a file where the store's directory is");
    sim.declare(|declaration| declaration.logs.push(GUEST))
        .await;
    let log = Name::from_static(native::LOG);
    let state = |sim: &Sim| sim.kernel(&GUEST).status().components.get(&log).cloned();
    let failed = sim
        .until(async || match state(&sim) {
            Some(State::Restarting(ended)) => Some(ended),
            _ => None,
        })
        .await;
    assert_matches!(failed, Ended::State(_));
    std::fs::remove_file(&store).expect("the file is removed");
    sim.until(async || (state(&sim) == Some(State::Running)).then_some(()))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_request_to_an_unreached_host_is_answered_retry() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let kernel = Placement {
            component: KERNEL,
            host: GUEST,
        };
        let reached = sim
            .request_as(&kernel, &KERNEL, Some(&CLOUD), Declared)
            .await;
        assert_matches!(reached, Ok(_));
        sim.partition(&GUEST, &CLOUD);
        let unreached = sim
            .request_as(&kernel, &KERNEL, Some(&CLOUD), Declared)
            .await;
        assert_matches!(unreached, Err(schema::Error::Retry(_)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_before_any_declaration_is_answered_retry() {
    let sim = Sim::builder(LOCKET).undeclared().start().await;
    let kernel = Placement {
        component: KERNEL,
        host: GUEST,
    };
    let undeclared = sim
        .request_as(&kernel, &KERNEL, Some(&CLOUD), Declared)
        .await;
    assert_matches!(undeclared, Err(schema::Error::Retry(_)));
}

#[tokio::test(start_paused = true)]
async fn a_stopped_kernel_answers_its_requests_in_flight_retry() {
    let (sim, prover) = started().await;
    let held = sim.request::<Prove>(&prover.component, Some(&prover.host), stalled());
    let stop = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        sim.stop(&GUEST).await;
    };
    let (held, ()) = tokio::join!(held, stop);
    assert_matches!(held, Err(schema::Error::Retry(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_and_its_streams_cross_iroh_whole() {
    let sim = Sim::builder(LOCKET).iroh().start().await;
    let prover = sim.place("prover", sim.guest("prover", &[GUEST])).await;
    let input: Vec<u8> = (0..=u8::MAX).cycle().take(1 << 20).collect();
    let chunks = input
        .chunks(CHUNK)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)));
    let request = prove(&[], chunks.collect());
    let proved = sim
        .request::<Prove>(&prover.component, Some(&prover.host), request)
        .await;
    let mut proved = proved.expect("the prover answers");
    let transcript: Vec<schema::Result<Bytes>> = proved.streams.remove(0).collect().await;
    let transcript: schema::Result<Vec<Bytes>> = transcript.into_iter().collect();
    let echoed: Vec<u8> = input.iter().map(|byte| byte.wrapping_add(1)).collect();
    assert_eq!(transcript.map(|chunks| chunks.concat()), Ok(echoed));
}

#[tokio::test(start_paused = true)]
async fn a_host_is_reached_at_the_id_the_key_derives() {
    let (sim, _) = started().await;
    let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
    for host in HOSTS {
        let derived = EndpointId::from(locket.child(&host).id());
        assert_eq!(sim.kernel(&host).id(), derived);
    }
}

#[tokio::test(start_paused = true)]
async fn a_component_folds_a_topic_as_the_kernel_does() {
    let sim = Sim::builder(LOCKET).start().await;
    let topics = BTreeMap::from([(Certificate::TOPIC, Mode::Read)]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    let probe = Component {
        grants,
        ..sim.guest("probe", &[CLOUD])
    };
    let probe = sim.place("probe", probe).await;
    let certificates = sim.log_as(&Principal::Operator).topic::<Certificate>();
    let certificate = |name: &str, chain: &str| Certificate {
        host: CLOUD,
        name: name.parse().expect("a hostname"),
        chain: chain.to_owned(),
    };
    for (name, chain) in [("a.example.org", "one"), ("b.example.org", "one")] {
        let set = certificates.set(&certificate(name, chain)).await;
        set.expect("appended");
    }
    let replaced = certificate("a.example.org", "two");
    certificates.set(&replaced).await.expect("appended");
    let removed = certificate::Key {
        host: CLOUD,
        name: "b.example.org".parse().expect("a hostname"),
    };
    let newest = certificates.delete(&removed).await.expect("appended");
    let mut table = Table::<Certificate>::default();
    let native = certificates.subscribe(Start::Newest).await;
    let mut native = native.expect("admitted");
    native.reach(&mut table, newest).await.expect("admitted");
    let rows = table.iter().map(|(key, event)| {
        let value = event.value.as_ref().map(schema::encode);
        (
            key.to_owned(),
            u64::from(event.offset),
            value.unwrap_or_default(),
        )
    });
    let folded = sim
        .call(
            &probe,
            Fold {
                offset: newest.into(),
            },
        )
        .await;
    assert_eq!(folded, Ok(rows.collect()));
}

#[tokio::test(start_paused = true)]
async fn a_component_restarted_refolds_and_acts_on_the_newest_declaration() {
    let sim = Sim::builder(LOCKET).start().await;
    sim.stop(&GUEST).await;
    let mut serials = Vec::new();
    for _ in 0..2 {
        let system = sim.nix().change(&GUEST);
        sim.declare(|declaration| {
            declaration.hosts.get_mut(&GUEST).expect("guest").system = Some(system);
        })
        .await;
        serials.push(sim.declaration().serial);
    }
    sim.start(&GUEST).await;
    let switch = sim.switched(&GUEST, serials[1]).await;
    assert_eq!(switch.stage, Stage::Done(Ok(())));
    assert_eq!(sim.stages(&GUEST, serials[0]).await, []);
}
