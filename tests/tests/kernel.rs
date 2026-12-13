//! The kernel's guarantees: every request has a principal that cannot be forged, a component
//! that fails is restarted, and a host runs exactly what the newest signed declaration specifies.

use std::assert_matches;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;
use identity::EndpointId;
use kernel::Message;
use log::Start;
use schema::certificate::{self, Certificate};
use schema::declaration::{Declaration, Signed};
use schema::kernel::{Declare, Declared, Diagnostic, Ended, State, Status};
use schema::log::Table;
use schema::native;
use schema::nix::{Stage, Switch};
use schema::test::{CLOUD, GUEST, LAPTOP};
use schema::{Event as _, Name, Placement, Principal};
use tests::guests::test::probe::probe::{Fold, WriteStderr};
use tests::guests::verify::prover::prover::{Check, Proof, Prove, Workload};
use tests::{Exit, LOCKET, Sim, Verb, each_seed};

/// The canonical locket's hosts, as `LOCKET` lists them.
const HOSTS: [Name; 3] = [LAPTOP, GUEST, CLOUD];

/// The kernel, a native component of every host.
const KERNEL: Name = Name::from_static(native::KERNEL);

/// The `component.toml` of an app that configures only its memory.
const PLAIN: &str = "memory = \"64 MiB\"\n";

/// The flake of the guest `prover`.
const PROVER: &str = "github:test/prover";

/// The app `prover`, of [`PROVER`], on `guest`.
const PROVING: &str = r#"
[apps.prover]
source = "github:test/prover"
hosts = ["guest"]
hostnames = []
"#;

/// The directory, below a host's root, where the guest `run` appends a line on each run and
/// reads how to exit, as defined in `tests/guests/run`.
const DATA: &str = "data";

/// The `component.toml` of the guest `run`, granted to write `/data`.
const RUNS: &str = r#"
memory = "64 MiB"

[grants]
filesystem = { "/data" = "write" }
"#;

/// The assertion message that the guest `prover`'s `check` writes to standard error when it traps
/// on a proof with no digest, as defined in `tests/guests/prover`.
const TRAPPED: &str = "a proof has a digest";

/// The maximum number of bytes in a stream chunk, as the guests read them.
const CHUNK: usize = 64 << 10;

/// Returns the component `component` on `host`.
fn placed(component: &str, host: Name) -> Placement {
    Placement {
        component: component.parse().expect("a component's name"),
        host,
    }
}

/// Returns the kernel of `host`.
fn kernel(host: Name) -> Placement {
    Placement {
        component: KERNEL,
        host,
    }
}

/// Returns `locket deploy --yes`.
fn deploy() -> Verb {
    Verb::Deploy {
        locket: None,
        yes: true,
    }
}

/// Returns a `check` of a proof with `digest`, which succeeds if `digest` is not empty.
fn check(digest: &[u8]) -> Check {
    Check {
        proof: Proof {
            digest: digest.to_vec(),
            took: 1,
        },
    }
}

/// Returns a `prove` of a workload tagged `tags`, over `input`.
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

/// Returns a `prove` of a workload tagged `stall` over an input that never ends, so the call is
/// pending until the instance ends.
fn stalled() -> Message<Prove> {
    let mut held = prove(&["stall"], Vec::new());
    held.streams = vec![Box::pin(stream::pending())];
    held
}

/// Returns the running declaration edited by `edit`, signed by a key that is not the locket's.
fn forged(sim: &Sim, edit: impl FnOnce(&mut Declaration)) -> Signed {
    let mut declaration = sim.declaration();
    edit(&mut declaration);
    let other = schema::test::root(!sim.seed()).child(&schema::test::LOCKET);
    Signed::sign(&declaration, &other)
}

/// Returns the state of `placement` in its host's status once `holds` returns true for it.
async fn state(sim: &Sim, placement: &Placement, holds: impl Fn(&State) -> bool) -> State {
    sim.until(async || {
        let status = sim.host(&placement.host).status();
        let state = status.components.get(&placement.component)?;
        holds(state).then(|| state.clone())
    })
    .await
}

/// Returns each diagnostic in the log, with the host whose kernel published it.
async fn diagnostics(sim: &Sim) -> Vec<(Name, Diagnostic)> {
    let records = sim.records(&Diagnostic::TOPIC).await.into_iter();
    let decoded = records.map(|record| record.decode::<Diagnostic>().expect("a diagnostic"));
    let lines = decoded.filter_map(|record| {
        let host = record.author.placement()?.host.clone();
        Some((host, record.value?))
    });
    lines.collect()
}

/// Starts the canonical locket with the app `prover` on `guest`, and with each of `apps`, given
/// by source and guest, declared as a flake. Returns the simulation and `prover` on `guest`.
async fn started(apps: &[(&str, &str)]) -> (Sim, Placement) {
    let mut builder = Sim::builder(&format!("{LOCKET}{PROVING}")).app(PROVER, "prover", PLAIN);
    for (source, guest) in apps {
        builder = builder.app(source, guest, PLAIN);
    }
    (builder.start().await, placed("prover", GUEST))
}

/// Starts the canonical locket with the app `run` on `guest`, granted `/data`, which exists on
/// the host's disk.
async fn running() -> Sim {
    let locket = format!(
        r#"{LOCKET}
[apps.run]
source = "github:test/run"
hosts = ["guest"]
hostnames = []
"#
    );
    let sim = Sim::builder(&locket).app("github:test/run", "run", RUNS);
    let sim = sim.undeclared().start().await;
    let data = sim.host(&GUEST).directories().root.join(DATA);
    std::fs::create_dir_all(data).expect("the host's directory is made");
    sim.deploy().await;
    sim
}

/// Returns the number of lines in `guest`'s `/data/runs`, one for each run of the guest `run`.
fn runs(sim: &Sim) -> usize {
    let file = sim.host(&GUEST).directories().root.join(DATA).join("runs");
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn a_sender_is_admitted_only_where_placed_on_its_host() {
    each_seed(async || {
        let verifier = r#"
[apps.verifier]
source = "github:test/verifier"
hosts = ["cloud"]
hostnames = []
"#;
        let sim = Sim::builder(&format!("{LOCKET}{PROVING}{verifier}"))
            .app(PROVER, "prover", PLAIN)
            .app("github:test/verifier", "site", PLAIN)
            .start()
            .await;
        let prover = placed("prover", GUEST);
        let placed_there = sim.component(&placed("verifier", CLOUD));
        assert_eq!(placed_there.call(&prover, check(b"x")).await, Ok(true));
        let elsewhere = sim.component(&placed("verifier", GUEST));
        let unplaced = elsewhere.call(&prover, check(b"x")).await;
        assert_matches!(unplaced, Err(schema::Error::Reject(_)));
    });
}

#[test]
fn a_peer_that_is_no_member_is_refused_at_the_connection() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let stranger = sim.stranger().await;
        let serial = sim.declaration().serial;
        let newer = sim.unstated(|declaration| declaration.serial += 1);
        for host in HOSTS {
            let hand = Declare {
                signed: newer.clone(),
            };
            let handed = stranger.call(&kernel(host.clone()), hand).await;
            assert_matches!(handed, Err(schema::Error::Retry(_)));
            assert_eq!(sim.host(&host).status().serial, Some(serial));
        }
    });
}

/// Runs in real time, because iroh's handshakes wait on real sockets that the paused clock would
/// race.
#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_is_no_member_is_refused_at_the_connection_on_iroh() {
    let sim = Sim::builder(LOCKET).iroh().start().await;
    let stranger = sim.stranger().await;
    let sent = stranger.call(&kernel(GUEST), Declared).await;
    assert_matches!(sent, Err(schema::Error::Retry(_)));
    let member = sim.component(&kernel(CLOUD));
    assert_matches!(member.call(&kernel(GUEST), Declared).await, Ok(Some(_)));
}

#[test]
fn a_declaration_is_handed_by_a_member_and_admitted_by_its_signature() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let member = sim.component(&kernel(GUEST));
        let serial = sim.declaration().serial + 1;
        let newer = sim.unstated(|declaration| declaration.serial = serial);
        for host in HOSTS {
            let hand = Declare {
                signed: newer.clone(),
            };
            assert_matches!(member.call(&kernel(host.clone()), hand).await, Ok(_));
            assert_eq!(sim.host(&host).status().serial, Some(serial));
        }
        let forge = Declare {
            signed: forged(&sim, |declaration| declaration.serial += 1),
        };
        let forged = member.call(&kernel(CLOUD), forge).await;
        assert_matches!(forged, Err(schema::Error::Reject(_)));
        assert_eq!(sim.host(&CLOUD).status().serial, Some(serial));
    });
}

#[test]
fn a_host_with_no_declaration_takes_one_from_the_lockets_key_alone() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let kept = sim.operator().call(&kernel(GUEST), Declared).await;
        let kept = kept.expect("the kernel answers").expect("it keeps one");
        let serial = sim.declaration().serial;
        sim.host(&CLOUD).lose().await;
        let hand = || Declare {
            signed: kept.clone(),
        };
        let member = sim.component(&kernel(GUEST));
        let handed = member.call(&kernel(CLOUD), hand()).await;
        assert_matches!(handed, Err(schema::Error::Retry(_)));
        assert_eq!(sim.host(&CLOUD).status().serial, None);
        assert_matches!(sim.operator().call(&kernel(CLOUD), hand()).await, Ok(_));
        assert_eq!(sim.host(&CLOUD).status().serial, Some(serial));
    });
}

#[test]
fn the_operator_is_whoever_holds_the_lockets_key() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        for host in HOSTS {
            let declared = sim.operator().call(&kernel(host), Declared).await;
            assert_matches!(declared, Ok(Some(_)));
        }
        let records = sim.records(&Signed::TOPIC).await;
        let authors: Vec<Principal> = records.into_iter().map(|record| record.author).collect();
        assert_eq!(authors, [Principal::Operator]);
    });
}

#[test]
fn a_trapped_instance_is_restarted_with_doubling_backoff() {
    each_seed(async || {
        let sim = running().await;
        let guest = sim.host(&GUEST);
        let exit = guest.directories().root.join(DATA).join("exit");
        std::fs::write(exit, "trap").expect("the exit is written");
        guest.reboot().await;
        let run = placed("run", GUEST);
        let restarting = state(&sim, &run, |state| matches!(state, State::Restarting(_)));
        assert_matches!(restarting.await, State::Restarting(Ended::Trap(_)));
        let mut starts = Vec::new();
        for count in 2..=10 {
            sim.until(async || (runs(&sim) >= count).then_some(()))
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
    });
}

#[test]
fn requests_in_flight_at_a_trap_are_answered_retry() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        let operator = sim.operator();
        let held = operator.request::<Prove>(&prover, stalled());
        let trap = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            operator.call(&prover, check(b"")).await
        };
        let (held, _) = tokio::join!(held, trap);
        assert_matches!(held, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_run_that_returns_an_error_is_restarted() {
    each_seed(async || {
        let sim = running().await;
        let guest = sim.host(&GUEST);
        let exit = guest.directories().root.join(DATA).join("exit");
        std::fs::write(exit, "err").expect("the exit is written");
        guest.reboot().await;
        let run = placed("run", GUEST);
        let restarting = state(&sim, &run, |state| matches!(state, State::Restarting(_)));
        assert_matches!(restarting.await, State::Restarting(Ended::Trap(_)));
        sim.until(async || (runs(&sim) >= 3).then_some(())).await;
    });
}

#[test]
fn a_component_whose_file_has_not_arrived_is_missing_until_it_arrives() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        let built = sim.declaration().components[&prover.component]
            .built()
            .cloned();
        let path = built.expect("the prover is built").path;
        let everywhere = PROVING.replace(r#"["guest"]"#, r#"["guest", "cloud"]"#);
        sim.write("locket.toml", &format!("{LOCKET}{everywhere}"))
            .await;
        sim.partition(&CLOUD, &GUEST);
        let on_cloud = placed("prover", CLOUD);
        let missing = async {
            let missing = state(&sim, &on_cloud, |state| {
                matches!(state, State::Missing { .. })
            });
            let missing = missing.await;
            sim.heal(&CLOUD, &GUEST);
            missing
        };
        let (deployed, missing) = tokio::join!(sim.run(deploy()), missing);
        let file = sim.host(&CLOUD).directories().root;
        let file = file.join(path.0.trim_start_matches('/'));
        let file = file.join(schema::declaration::WASM);
        assert_eq!(
            missing,
            State::Missing {
                file: file.display().to_string()
            }
        );
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        let status = sim.host(&CLOUD).status();
        assert_eq!(status.components[&on_cloud.component], State::Running);
    });
}

#[test]
fn a_changed_component_is_replaced_once_its_replacement_runs() {
    each_seed(async || {
        let (sim, prover) = started(&[("github:test/web", "web")]).await;
        let changed = PROVING.replace("github:test/prover", "github:test/web");
        sim.write("locket.toml", &format!("{LOCKET}{changed}"))
            .await;
        sim.nix().hold();
        let operator = sim.operator();
        let replacing = async {
            let replacing = state(&sim, &prover, |state| *state != State::Running).await;
            let old = operator.call(&prover, check(b"x")).await;
            sim.nix().release();
            (replacing, old)
        };
        let (deployed, (replacing, old)) = tokio::join!(sim.run(deploy()), replacing);
        assert_eq!(replacing, State::Replacing(None));
        assert_eq!(old, Ok(true));
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        let new = sim.operator().call(&prover, check(b"x")).await;
        assert_matches!(new, Err(schema::Error::Reject(_)));
    });
}

#[test]
fn a_replacement_that_fails_leaves_the_old_serving() {
    each_seed(async || {
        let (sim, prover) = started(&[("github:test/broken", "broken")]).await;
        let broken = PROVING.replace("github:test/prover", "github:test/broken");
        sim.write("locket.toml", &format!("{LOCKET}{broken}")).await;
        let operator = sim.operator();
        let failed = async {
            let failed = state(&sim, &prover, |state| {
                matches!(state, State::Replacing(Some(_)))
            });
            let failed = failed.await;
            (failed, operator.call(&prover, check(b"x")).await)
        };
        let (deployed, (failed, old)) = tokio::join!(sim.run(deploy()), failed);
        assert_matches!(failed, State::Replacing(Some(Ended::Compile(_))));
        assert_eq!(old, Ok(true));
        assert_matches!(deployed.exit, Ok(Exit::Unfinished));
    });
}

#[test]
fn a_host_applies_a_newer_declaration_the_locket_signed() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let serial = sim.declaration().serial + 1;
        let newer = sim.unstated(|declaration| declaration.serial = serial);
        for host in HOSTS {
            let hand = Declare {
                signed: newer.clone(),
            };
            let handed = sim.operator().call(&kernel(host.clone()), hand).await;
            assert_matches!(handed, Ok(_));
            assert_eq!(sim.host(&host).status().serial, Some(serial));
        }
    });
}

#[test]
fn a_forged_declaration_is_refused() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let kept = sim.host(&GUEST).declaration();
        let forge = Declare {
            signed: forged(&sim, |declaration| declaration.serial += 1),
        };
        let forged = sim.operator().call(&kernel(GUEST), forge).await;
        assert_matches!(forged, Err(schema::Error::Reject(_)));
        assert_eq!(sim.host(&GUEST).declaration(), kept);
    });
}

#[test]
fn a_declaration_not_above_the_kept_serial_is_refused() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let older = Declare {
            signed: sim.unstated(|declaration| declaration.serial -= 1),
        };
        let refused = sim.operator().call(&kernel(GUEST), older).await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
    });
}

#[test]
fn the_kept_declaration_handed_again_changes_nothing() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let status = sim.host(&GUEST).status();
        let kept = sim.operator().call(&kernel(GUEST), Declared).await;
        let kept = kept.expect("the kernel answers").expect("it keeps one");
        let hand = Declare { signed: kept };
        assert_matches!(sim.operator().call(&kernel(GUEST), hand).await, Ok(_));
        assert_eq!(sim.host(&GUEST).status(), status);
    });
}

#[test]
fn a_host_applies_a_declaration_published_on_the_log() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let serial = sim.declaration().serial + 1;
        let newer = sim.unstated(|declaration| declaration.serial = serial);
        let declarations = sim.operator().log().topic::<Signed>();
        declarations.publish(&newer).await.expect("published");
        for host in HOSTS {
            let host = sim.host(&host);
            sim.until(async || (host.status().serial == Some(serial)).then_some(()))
                .await;
        }
    });
}

#[test]
fn a_host_starts_from_its_kept_declaration_without_the_log() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        let guest = sim.host(&GUEST);
        let kept = guest.declaration().expect("a declaration is kept");
        sim.host(&CLOUD).stop().await;
        guest.reboot().await;
        assert_eq!(guest.declaration(), Some(kept.clone()));
        state(&sim, &prover, |state| *state == State::Running).await;
        let status = Status {
            addresses: guest.addresses(),
            ..schema::test::status(&kept, &GUEST)
        };
        assert_eq!(guest.status(), status);
    });
}

#[test]
fn a_host_runs_only_the_components_placed_on_it() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        sim.write("locket.toml", LOCKET).await;
        sim.deploy().await;
        let guest = sim.host(&GUEST);
        let status = Status {
            addresses: guest.addresses(),
            ..schema::test::status(&sim.declaration(), &GUEST)
        };
        assert_eq!(guest.status(), status);
        let removed = sim.operator().call(&prover, check(b"x")).await;
        assert_matches!(removed, Err(schema::Error::Reject(_)));
    });
}

#[test]
fn the_kernel_answers_the_declaration_it_keeps() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let declared = sim.operator().call(&kernel(GUEST), Declared).await;
        let declared = declared.expect("the kernel answers").expect("it keeps one");
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        assert_eq!(declared.open(&locket.id()).ok(), Some(sim.declaration()));
    });
}

#[test]
fn a_status_event_is_published_at_each_change() {
    each_seed(async || {
        let (sim, _) = started(&[]).await;
        sim.write("locket.toml", LOCKET).await;
        sim.deploy().await;
        sim.settled().await;
        let statuses = HOSTS.map(|host| (host.clone(), sim.host(&host).status()));
        assert_eq!(sim.table::<Status>().await, statuses.into());
    });
}

#[test]
fn a_line_on_standard_error_is_a_diagnostic() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        let _trapped = sim.operator().call(&prover, check(b"")).await;
        let line = Diagnostic {
            component: prover.component,
            line: TRAPPED.to_owned(),
            lost: 0,
        };
        let published = (GUEST, line);
        sim.until(async || diagnostics(&sim).await.contains(&published).then_some(()))
            .await;
    });
}

#[test]
fn lines_written_faster_than_the_log_takes_them_are_lost_and_counted_in_the_next_diagnostic() {
    each_seed(async || {
        let probing = r#"
[apps.probe]
source = "github:test/probe"
hosts = ["guest"]
hostnames = []
"#;
        let sim = Sim::builder(&format!("{LOCKET}{probing}"))
            .app("github:test/probe", "probe", PLAIN)
            .start()
            .await;
        let probe = placed("probe", GUEST);
        let operator = sim.operator();
        let written = 1024;
        let flood = WriteStderr {
            lines: (0..written).map(|line| line.to_string()).collect(),
        };
        assert_eq!(operator.call(&probe, flood).await, Ok(()));
        tokio::time::sleep(Duration::from_secs(60)).await;
        let last = WriteStderr {
            lines: vec!["last".to_owned()],
        };
        assert_eq!(operator.call(&probe, last).await, Ok(()));
        let lines = sim
            .until(async || {
                let lines = diagnostics(&sim).await.into_iter();
                let probes = lines
                    .filter(|(host, line)| *host == GUEST && line.component == probe.component);
                let written = probes
                    .map(|(_, line)| line)
                    .filter(|line| line.line == "last" || line.line.parse::<u64>().is_ok());
                let lines: Vec<Diagnostic> = written.collect();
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
    });
}

#[test]
fn a_log_store_that_does_not_open_is_not_running_until_it_opens() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let guest = sim.host(&GUEST);
        let store = guest.directories().state.join(native::LOG);
        drop(std::fs::remove_dir_all(&store));
        std::fs::write(&store, b"").expect("a file where the store's directory is");
        let builder = "platform = \"aarch64-linux\"\nroles = [\"builder\"]";
        let logs = LOCKET.replace(
            builder,
            &builder.replace(r#""builder""#, r#""builder", "log""#),
        );
        assert_ne!(logs, LOCKET, "the guest's roles are rewritten");
        sim.write("locket.toml", &logs).await;
        let log = placed(native::LOG, GUEST);
        let opened = async {
            let failed = state(&sim, &log, |state| matches!(state, State::Restarting(_)));
            let failed = failed.await;
            std::fs::remove_file(&store).expect("the file is removed");
            failed
        };
        let (deployed, failed) = tokio::join!(sim.run(deploy()), opened);
        assert_matches!(failed, State::Restarting(Ended::State(_)));
        assert_matches!(deployed.exit, Ok(Exit::Converged | Exit::Failed));
        state(&sim, &log, |state| *state == State::Running).await;
    });
}

#[test]
fn a_request_to_an_unreached_host_is_answered_retry() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let guest = sim.component(&kernel(GUEST));
        assert_matches!(guest.call(&kernel(CLOUD), Declared).await, Ok(_));
        sim.partition(&GUEST, &CLOUD);
        let unreached = guest.call(&kernel(CLOUD), Declared).await;
        assert_matches!(unreached, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_request_before_any_declaration_is_answered_retry() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET).undeclared().start().await;
        let guest = sim.component(&kernel(GUEST));
        let undeclared = guest.call(&kernel(CLOUD), Declared).await;
        assert_matches!(undeclared, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_stopped_kernel_answers_its_requests_in_flight_retry() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        let operator = sim.operator();
        let held = operator.request::<Prove>(&prover, stalled());
        let stop = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            sim.host(&GUEST).stop().await;
        };
        let (held, ()) = tokio::join!(held, stop);
        assert_matches!(held, Err(schema::Error::Retry(_)));
    });
}

/// Runs in real time, because iroh's handshakes wait on real sockets that the paused clock would
/// race.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_and_its_streams_cross_iroh_whole() {
    let sim = Sim::builder(&format!("{LOCKET}{PROVING}"))
        .app(PROVER, "prover", PLAIN)
        .iroh()
        .start()
        .await;
    let prover = placed("prover", GUEST);
    let input: Vec<u8> = (0..=u8::MAX).cycle().take(1 << 20).collect();
    let chunks = input
        .chunks(CHUNK)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)));
    let request = prove(&[], chunks.collect());
    let proved = sim.operator().request::<Prove>(&prover, request).await;
    let mut proved = proved.expect("the prover answers");
    let transcript: Vec<schema::Result<Bytes>> = proved.streams.remove(0).collect().await;
    let transcript: schema::Result<Vec<Bytes>> = transcript.into_iter().collect();
    let echoed: Vec<u8> = input.iter().map(|byte| byte.wrapping_add(1)).collect();
    assert_eq!(transcript.map(|chunks| chunks.concat()), Ok(echoed));
}

#[test]
fn a_host_is_reached_at_the_id_the_key_derives() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        for host in HOSTS {
            let derived = EndpointId::from(locket.child(&host).id());
            assert_eq!(sim.host(&host).id(), derived);
        }
    });
}

#[test]
fn a_component_folds_a_topic_as_the_kernel_does() {
    each_seed(async || {
        let probing = r#"
[apps.probe]
source = "github:test/probe"
hosts = ["cloud"]
hostnames = []
"#;
        let topic = Certificate::TOPIC;
        let reads = format!("{PLAIN}\n[grants]\ntopics = {{ \"{topic}\" = \"read\" }}\n");
        let sim = Sim::builder(&format!("{LOCKET}{probing}"))
            .app("github:test/probe", "probe", &reads)
            .start()
            .await;
        let probe = placed("probe", CLOUD);
        let certificates = sim.operator().log().topic::<Certificate>();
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
        let fold = Fold {
            offset: newest.into(),
        };
        let folded = sim.operator().call(&probe, fold).await;
        assert_eq!(folded, Ok(rows.collect()));
    });
}

#[test]
fn a_component_restarted_refolds_and_acts_on_the_newest_declaration() {
    each_seed(async || {
        let logs = r#"
[locket]
name = "test"

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder", "log"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object"]
modules = ["base"]
users = []

[hosts.store]
platform = "aarch64-linux"
roles = ["log"]
modules = ["base"]
users = []
"#;
        let store = Name::from_static("store");
        let sim = Sim::new(logs).await;
        sim.host(&store).stop().await;
        let mut serials = Vec::new();
        for _ in 0..2 {
            sim.nix().change(&store);
            let deployed = sim.run(deploy()).await;
            assert_matches!(deployed.exit, Ok(Exit::Failed | Exit::Unfinished));
            serials.push(sim.declaration().serial);
        }
        sim.host(&store).start().await;
        let switch = sim.ended::<Switch>(&store, serials[1]).await;
        assert_eq!(switch.stage, Stage::Done(Ok(())));
        let records = sim.records(&Switch::TOPIC).await.into_iter();
        let switches = records.filter_map(|record| record.decode::<Switch>().ok()?.value);
        let first = switches.filter(|switch| switch.host == store && switch.serial == serials[0]);
        assert_eq!(first.count(), 0);
    });
}
