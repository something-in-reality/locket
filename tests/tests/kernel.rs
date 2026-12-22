//! The kernel's guarantees: every request has a caller that cannot be forged, a component
//! that fails is restarted, and a host runs exactly what the newest signed declaration specifies.

use std::assert_matches;
use std::collections::BTreeSet;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;
use kernel::Message;
use manifest::Locket;
use schema::certificate::Certificate;
use schema::declaration::{Declaration, Envelope, Platform};
use schema::kernel::{Declare, Declared, Ended, State, Status};
use schema::native::{self, KERNEL};
use schema::nix::{Serve, Stage, Switch};
use schema::test::{CLOUD, GUEST, LAPTOP, SITE};
use schema::{Caller, Event as _, Hostname, Name, Placement, Site};
use tests::guests::probe::{Fold, Print};
use tests::guests::prover::bindings::verify::prover::prover::{Proof, Workload};
use tests::guests::prover::{Check, Prove};
use tests::{
    Exit, HOSTS, KeyAction, PLAIN, Sim, VM, Verb, app, deploy, each_seed, guested, host, kernel,
    locket, placed, probed, probing, with_apps,
};
use tokio::time::timeout;

/// The flake of the guest `prover`.
const PROVER: &str = "github:test/prover";

/// The longest a test on iroh waits on one step, in real time, starting the locket included.
const STEP: Duration = Duration::from_secs(60);

/// Returns the canonical locket with the app `prover`, of [`PROVER`], on `guest`.
fn proving() -> Locket {
    with_apps(locket(), &[("prover", GUEST)])
}

/// The component's directory, below a host's state directory, where the guest `run` appends a
/// line on each run and reads how to exit, as defined in `tests/guests/run`.
const RUN: &str = "run";

/// The component that switches a NixOS host.
const NIXOS: Name = Name::from_static("nixos");

/// The assertion message that the guest `prover`'s `check` writes to standard error when it traps
/// on a proof with no digest, as defined in `tests/guests/prover`.
const TRAPPED: &str = "a proof has a digest";

/// The maximum number of bytes in a stream chunk, as the guests read them.
const CHUNK: usize = 64 << 10;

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
    let mut stalled = prove(&["stall"], Vec::new());
    stalled.streams = vec![Box::pin(stream::pending())];
    stalled
}

/// Returns the running declaration edited by `edit`, signed by a key that is not the locket's, as
/// the request that hands it to a kernel.
fn forged(sim: &Sim, edit: impl FnOnce(&mut Declaration)) -> Declare {
    let mut declaration = sim.declaration();
    edit(&mut declaration);
    let other = schema::test::root(!sim.seed()).child(&schema::test::LOCKET);
    Envelope::seal(&declaration, &other).into()
}

/// Returns each line that the kernel of `host` has output of `component`, in order.
fn lines(sim: &Sim, host: &Name, component: &Name) -> Vec<String> {
    let lines = sim.lines().into_iter();
    let written = lines.filter(|line| line.host == *host && line.component == *component);
    written.map(|line| line.line).collect()
}

/// Starts the canonical locket with the app `prover` on `guest`, and with each of `apps`, given
/// by source and guest, declared as a flake. Returns the simulation and `prover` on `guest`.
async fn started(apps: &[(&str, &str)]) -> (Sim, Placement) {
    let mut builder = Sim::builder(proving()).app(PROVER, "prover", PLAIN);
    for (source, guest) in apps {
        builder = builder.app(source, guest, PLAIN);
    }
    (builder.start().await, placed("prover", GUEST))
}

/// Starts the canonical locket with the app `run` on `guest`, connected for its directory.
async fn running() -> Sim {
    let sim =
        Sim::builder(with_apps(locket(), &[("run", GUEST)])).app("github:test/run", "run", PLAIN);
    sim.start().await
}

/// Writes `how` as the file `exit` in the directory of `run` on `guest`, which the guest `run`
/// reads to decide how it exits.
fn exits(sim: &Sim, how: &str) {
    let directory = sim.host(&GUEST).directories().state.join(RUN);
    std::fs::create_dir_all(&directory).expect("the directory is created");
    std::fs::write(directory.join("exit"), how).expect("the exit is written");
}

/// Returns the number of lines in the file `runs` in the directory of `run` on `host`, one for
/// each run of the guest `run` there.
fn runs(sim: &Sim, host: &Name) -> usize {
    let file = sim.host(host).directories().state.join(RUN).join("runs");
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn a_sender_is_admitted_only_where_placed_on_its_host() {
    each_seed(async || {
        let mut locket = proving();
        locket
            .apps
            .insert(Name::from_static("verifier"), app(CLOUD, []));
        let sim = Sim::builder(locket)
            .app(PROVER, "prover", PLAIN)
            .app("github:test/verifier", "verifier", PLAIN)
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
fn a_newer_serial_handed_by_a_peer_that_is_no_member_is_refused_at_the_connection() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let stranger = sim.stranger().await;
        let serial = sim.declaration().serial;
        let newer = sim.edited(|declaration| declaration.serial += 1);
        for host in HOSTS {
            let hand = newer.clone();
            let handed = stranger.call(&kernel(host.clone()), hand).await;
            assert_matches!(handed, Err(schema::Error::Retry(_)));
            assert_eq!(sim.host(&host).serial(), Some(serial));
        }
    });
}

#[test]
fn a_declaration_is_handed_by_a_member_and_admitted_by_its_signature() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let member = sim.component(&placed("edge", GUEST));
        let serial = sim.declaration().serial + 1;
        let newer = sim.edited(|declaration| declaration.serial = serial);
        for host in HOSTS {
            let hand = newer.clone();
            assert_matches!(member.call(&kernel(host.clone()), hand).await, Ok(_));
            assert_eq!(sim.host(&host).serial(), Some(serial));
        }
        let forge = forged(&sim, |declaration| declaration.serial += 1);
        let forged = member.call(&kernel(CLOUD), forge).await;
        assert_matches!(forged, Err(schema::Error::Reject(_)));
        assert_eq!(sim.host(&CLOUD).serial(), Some(serial));
    });
}

#[test]
fn a_host_with_no_declaration_takes_one_from_the_lockets_key_alone() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let kept = sim
            .operator()
            .call(&kernel(GUEST), Declared { after: None })
            .await;
        let kept = kept
            .expect("the kernel answers")
            .pop()
            .expect("it keeps one");
        let kept = Declare {
            envelope: kept.0,
            body: kept.1,
        };
        let serial = sim.declaration().serial;
        sim.host(&CLOUD).lose().await;
        let hand = || kept.clone();
        let member = sim.component(&placed("edge", GUEST));
        let handed = member.call(&kernel(CLOUD), hand()).await;
        assert_matches!(handed, Err(schema::Error::Retry(_)));
        assert_eq!(sim.host(&CLOUD).serial(), None);
        assert_matches!(sim.operator().call(&kernel(CLOUD), hand()).await, Ok(_));
        assert_eq!(sim.host(&CLOUD).serial(), Some(serial));
    });
}

/// Returns the component `component` at the operator's site, which the command runs.
fn operators(component: &str) -> Placement {
    Placement {
        component: component.parse().expect("a component's name"),
        site: Site::Operator,
    }
}

#[test]
fn only_the_command_is_the_operator() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let provider = sim.component(&operators("cloudflare"));
        for host in HOSTS {
            let declared = sim
                .operator()
                .call(&kernel(host.clone()), Declared { after: None })
                .await;
            assert_matches!(declared, Ok(kept) if !kept.is_empty());
            let refused = provider.call(&kernel(host), Declared { after: None }).await;
            assert_matches!(refused, Err(schema::Error::Reject(_)));
        }
        let records = sim.records(&Envelope::TOPIC).await;
        let authors: Vec<Caller> = records.into_iter().map(|record| record.by).collect();
        assert_eq!(authors, [Caller::Operator]);
    });
}

#[test]
fn a_request_from_an_operator_component_is_admitted_by_its_route() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let edge = sim.component(&operators("edge"));
        for host in HOSTS {
            let declared = edge.call(&kernel(host), Declared { after: None }).await;
            assert_matches!(declared, Ok(kept) if !kept.is_empty());
        }
        let builder = placed("builder", GUEST);
        let serve = || Message {
            value: Serve {},
            streams: vec![stream::empty().boxed()],
        };
        let refused = edge.request::<Serve>(&builder, serve()).await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
        let served = sim.operator().request::<Serve>(&builder, serve()).await;
        assert_matches!(served, Ok(_));
    });
}

#[test]
fn a_trapped_instance_restarts_after_one_two_four_seconds() {
    each_seed(async || {
        let sim = running().await;
        exits(&sim, "trap");
        sim.host(&GUEST).reboot().await;
        let run = placed("run", GUEST);
        let restarting = sim.state(&run, |state| matches!(state, State::Restarting(_)));
        assert_matches!(restarting.await, State::Restarting(Ended::Trap(_)));
        let mut starts = Vec::new();
        for count in 2..=10 {
            sim.until(async || (runs(&sim, &GUEST) >= count).then_some(()))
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
        let pending = operator.request::<Prove>(&prover, stalled());
        let trap = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            operator.call(&prover, check(b"")).await
        };
        let (pending, _) = tokio::join!(pending, trap);
        assert_matches!(pending, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_run_that_returns_an_error_is_restarted() {
    each_seed(async || {
        let sim = running().await;
        exits(&sim, "err");
        sim.host(&GUEST).reboot().await;
        let run = placed("run", GUEST);
        let restarting = sim.state(&run, |state| matches!(state, State::Restarting(_)));
        assert_matches!(restarting.await, State::Restarting(Ended::Trap(_)));
        sim.until(async || (runs(&sim, &GUEST) >= 3).then_some(()))
            .await;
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
        sim.configure(|configured| *configured = with_apps(locket(), &[("prover", CLOUD)]));
        sim.partition(&CLOUD, &GUEST);
        let on_cloud = placed("prover", CLOUD);
        let missing = async {
            let missing = sim.state(&on_cloud, |state| matches!(state, State::Missing { .. }));
            let missing = missing.await;
            sim.heal(&CLOUD, &GUEST);
            missing
        };
        let (deployed, missing) = tokio::join!(sim.run(deploy()), missing);
        let file = sim.host(&CLOUD).directories().root;
        let file = file.join(path.as_str().trim_start_matches('/'));
        let file = file.join(schema::declaration::WASM);
        assert_eq!(
            missing,
            State::Missing {
                file: file.display().to_string()
            }
        );
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        let status = sim.status(&CLOUD).await.expect("cloud's status");
        assert_eq!(status.components[&on_cloud.component], State::Running);
    });
}

#[test]
fn adding_a_host_replaces_no_instance_on_the_other_hosts() {
    each_seed(async || {
        let sim = running().await;
        sim.configure(|locket| {
            let vm = guested().hosts.remove(&VM).expect("the guest");
            locket.hosts.insert(VM, vm);
        });
        // The Mac's system configures its new guest, which its hypervisor creates when it switches.
        sim.change(&LAPTOP);
        sim.deploy().await;
        sim.settled().await;
        assert_eq!(runs(&sim, &GUEST), 1);
    });
}

#[test]
fn a_changed_component_is_replaced_once_its_replacement_runs() {
    each_seed(async || {
        let (sim, prover) = started(&[("github:test/web", "web")]).await;
        sim.lock("prover", "github:test/web");
        sim.nix().hold();
        let operator = sim.operator();
        let replacing = async {
            let replacing = sim.state(&prover, |state| *state != State::Running).await;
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
        sim.lock("prover", "github:test/broken");
        let operator = sim.operator();
        let failed = async {
            let failed = sim.state(&prover, |state| matches!(state, State::Replacing(Some(_))));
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
fn a_declaration_not_above_the_stored_serial_is_refused() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let kept = sim.host(&GUEST).declaration();
        let older = sim.edited(|declaration| declaration.serial -= 1);
        let other = sim.edited(|declaration| {
            declaration.components.remove(&SITE);
        });
        for declaration in [older, other] {
            let refused = sim.operator().call(&kernel(GUEST), declaration).await;
            assert_matches!(refused, Err(schema::Error::Reject(_)));
            assert_eq!(sim.host(&GUEST).declaration(), kept);
        }
    });
}

#[test]
fn the_stored_declaration_handed_again_changes_nothing() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let status = sim.status(&GUEST).await;
        let kept = sim
            .operator()
            .call(&kernel(GUEST), Declared { after: None })
            .await;
        let (envelope, body) = kept
            .expect("the kernel answers")
            .pop()
            .expect("it keeps one");
        let hand = Declare { envelope, body };
        assert_matches!(sim.operator().call(&kernel(GUEST), hand).await, Ok(_));
        sim.settled().await;
        assert_eq!(sim.status(&GUEST).await, status);
    });
}

#[test]
fn a_host_applies_a_newer_serial_published_in_the_database() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let serial = sim.declaration().serial + 1;
        let newer = sim.edited(|declaration| declaration.serial = serial);
        sim.operator().publish(&newer).await.expect("published");
        for host in HOSTS {
            let host = sim.host(&host);
            sim.until(async || (host.serial() == Some(serial)).then_some(()))
                .await;
        }
    });
}

// Each host has a minute to read the forged declaration, then applies the newer one.
#[test]
fn a_host_passes_over_a_published_declaration_that_the_lockets_key_did_not_sign() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let serial = sim.declaration().serial;
        let forge = forged(&sim, |declaration| declaration.serial = serial + 1);
        sim.operator().publish(&forge).await.expect("published");
        tokio::time::sleep(Duration::from_secs(60)).await;
        let newer = sim.edited(|declaration| declaration.serial = serial + 2);
        sim.operator().publish(&newer).await.expect("published");
        for host in HOSTS {
            let host = sim.host(&host);
            sim.until(async || (host.serial() == Some(serial + 2)).then_some(()))
                .await;
        }
    });
}

#[test]
fn a_host_starts_from_its_stored_declaration_without_the_database() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        let guest = sim.host(&GUEST);
        let kept = guest.declaration().expect("a declaration is kept");
        sim.host(&CLOUD).stop().await;
        guest.reboot().await;
        assert_eq!(guest.declaration(), Some(kept));
        let checked = sim.until(async || sim.operator().call(&prover, check(b"x")).await.ok());
        assert!(checked.await);
    });
}

#[test]
fn a_host_starts_alone_from_the_first_files_that_the_command_writes_for_it() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        let directory = tempfile::tempdir().expect("a temporary directory");
        let written = async |host: &Name| {
            let directory = directory.path().join(host.as_str());
            let credential = Verb::Key {
                action: KeyAction::Credential {
                    host: host.clone(),
                    directory: directory.clone(),
                },
            };
            let ran = sim.run(credential).await;
            assert_matches!(ran.exit, Ok(Exit::Converged), "{}", ran.text);
            ["locket.cred", "declarations"]
                .map(|file| std::fs::read(directory.join(file)).expect("the file is written"))
        };
        let [credential, declarations] = written(&CLOUD).await;
        let minted = locket().credential(&schema::test::root(sim.seed()), &CLOUD);
        assert!(credential == *minted.to_bytes(), "another credential");
        assert!(
            written(&GUEST).await[1] == declarations,
            "another declaration"
        );
        for host in [&GUEST, &CLOUD] {
            sim.host(host).stop().await;
        }
        let cloud = sim.host(&CLOUD);
        let stored = cloud.directories().state.join(KERNEL.as_str());
        std::fs::write(stored.join("declarations"), declarations).expect("installed");
        cloud.start().await;
        assert_eq!(cloud.serial(), Some(1));
        let nixos = Placement {
            component: NIXOS,
            site: Site::Host(CLOUD),
        };
        sim.state(&nixos, |state| *state == State::Running).await;
    });
}

#[test]
fn a_host_whose_stored_declaration_does_not_decode_starts_without_one_until_it_is_handed_one() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST);
        guest.stop().await;
        let stored = guest.directories().state.join(KERNEL.as_str());
        std::fs::write(stored.join("declarations"), b"no declaration").expect("written");
        guest.start().await;
        assert_eq!(guest.serial(), None);
        sim.deploy().await;
        assert_eq!(guest.serial(), Some(sim.declaration().serial));
    });
}

#[test]
fn a_host_runs_only_the_components_placed_on_it() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        sim.configure(|configured| *configured = locket());
        sim.deploy().await;
        let guest = sim.host(&GUEST);
        let status = Status {
            addresses: guest.addresses(),
            ..schema::test::status(&sim.declaration(), &GUEST)
        };
        assert_eq!(sim.status(&GUEST).await, Some(status));
        let removed = sim.operator().call(&prover, check(b"x")).await;
        assert_matches!(removed, Err(schema::Error::Reject(_)));
    });
}

#[test]
fn the_kernel_answers_the_declaration_it_stores() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let declared = sim
            .operator()
            .call(&kernel(GUEST), Declared { after: None })
            .await;
        let (envelope, body) = declared
            .expect("the kernel answers")
            .pop()
            .expect("it keeps one");
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        assert_eq!(
            envelope.open(&body, &locket.id()).ok(),
            Some(sim.declaration())
        );
    });
}

#[test]
fn a_status_event_is_published_at_each_change() {
    each_seed(async || {
        let (sim, _) = started(&[]).await;
        sim.configure(|configured| *configured = locket());
        sim.deploy().await;
        sim.settled().await;
        let declaration = sim.declaration();
        let statuses = HOSTS.map(|host| {
            let status = Status {
                addresses: sim.host(&host).addresses(),
                ..schema::test::status(&declaration, &host)
            };
            (host, status)
        });
        assert_eq!(sim.table::<Status>().await, statuses.into());
    });
}

#[test]
fn the_kernels_status_is_authored_by_the_kernel_through_its_route() {
    each_seed(async || {
        let sim = Sim::builder(locket()).start().await;
        sim.settled().await;
        let records = sim.records(&Status::TOPIC).await;
        let authors: BTreeSet<(Option<String>, Caller)> = records
            .into_iter()
            .map(|record| (record.key, record.by))
            .collect();
        let kernels = HOSTS.map(|host| (Some(host.to_string()), Caller::Component(kernel(host))));
        assert_eq!(authors, kernels.into());
    });
}

#[test]
fn a_component_that_ends_says_why_in_its_hosts_output_and_its_status() {
    each_seed(async || {
        let sim = running().await;
        exits(&sim, "trap");
        sim.host(&GUEST).reboot().await;
        let run = placed(RUN, GUEST);
        let state = sim.state(&run, |state| matches!(state, State::Restarting(_)));
        let State::Restarting(ended) = state.await else {
            unreachable!("the state is `restarting`")
        };
        assert_matches!(ended, Ended::Trap(_));
        let lines = lines(&sim, &GUEST, &run.component);
        let panicked = lines.iter().any(|line| line.contains("the run traps"));
        assert!(panicked, "{lines:?}");
        assert!(
            lines.contains(&format!("instance ended: {ended}")),
            "{lines:?}"
        );
    });
}

#[test]
fn a_kernel_outputs_every_line_of_a_components_output_in_order_and_no_event() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), GUEST, &probing("")).await;
        let numbers = |from: u32| -> Vec<String> {
            let numbers = from..from + 1024;
            numbers.map(|number| format!("printed {number}")).collect()
        };
        let print = Print {
            output: numbers(0),
            error: numbers(1024),
        };
        assert_eq!(sim.operator().call(&probe, print).await, Ok(()));
        let printed = [numbers(0), numbers(1024)].concat();
        assert_eq!(lines(&sim, &GUEST, &probe.component), printed);
        for topic in sim.declaration().topics.into_keys() {
            let records = sim.records(&topic).await.into_iter();
            let mut values = records.filter_map(|record| record.value);
            let holds = |value: &Vec<u8>| value.windows(8).any(|bytes| bytes == b"printed ");
            assert!(!values.any(|value| holds(&value)), "{topic}");
        }
    });
}

#[test]
fn a_request_to_an_unreached_host_is_answered_retry() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.component(&placed("edge", GUEST));
        assert_matches!(
            guest.call(&kernel(CLOUD), Declared { after: None }).await,
            Ok(_)
        );
        sim.partition(&GUEST, &CLOUD);
        let unreached = guest.call(&kernel(CLOUD), Declared { after: None }).await;
        assert_matches!(unreached, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_request_before_any_declaration_is_answered_retry() {
    each_seed(async || {
        let sim = Sim::builder(locket()).undeclared().start().await;
        let guest = sim.component(&placed("edge", GUEST));
        let undeclared = guest.call(&kernel(CLOUD), Declared { after: None }).await;
        assert_matches!(undeclared, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_receiver_behind_a_newer_serial_handed_to_the_sender_answers_retry_not_reject() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        let unplaced = sim.component(&placed("verifier", CLOUD));
        let refused = unplaced.call(&prover, check(b"x")).await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
        let newer = sim.edited(|declaration| declaration.serial += 1);
        assert_matches!(sim.operator().call(&kernel(CLOUD), newer).await, Ok(_));
        let behind = unplaced.call(&prover, check(b"x")).await;
        assert_matches!(behind, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_stopped_kernel_answers_its_requests_in_flight_retry() {
    each_seed(async || {
        let (sim, prover) = started(&[]).await;
        let operator = sim.operator();
        let pending = operator.request::<Prove>(&prover, stalled());
        let stop = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            sim.host(&GUEST).stop().await;
        };
        let (pending, ()) = tokio::join!(pending, stop);
        assert_matches!(pending, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_message_and_its_streams_cross_iroh_whole() {
    tests::in_real_time(async || {
        let started = Sim::builder(proving())
            .app(PROVER, "prover", PLAIN)
            .iroh()
            .start();
        let sim = timeout(STEP, started)
            .await
            .expect("the locket starts in time");
        let prover = placed("prover", GUEST);
        let input: Vec<u8> = (0..=u8::MAX).cycle().take(1 << 20).collect();
        let chunks = input
            .chunks(CHUNK)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)));
        let request = prove(&[], chunks.collect());
        let proved = timeout(STEP, sim.operator().request::<Prove>(&prover, request)).await;
        let proved = proved.expect("the prover answers in time");
        let mut proved = proved.expect("the prover answers");
        let transcript = timeout(STEP, proved.streams.remove(0).collect::<Vec<_>>()).await;
        let transcript: Vec<schema::Result<Bytes>> =
            transcript.expect("the transcript ends in time");
        let transcript: schema::Result<Vec<Bytes>> = transcript.into_iter().collect();
        let echoed: Vec<u8> = input.iter().map(|byte| byte.wrapping_add(1)).collect();
        assert_eq!(transcript.map(|chunks| chunks.concat()), Ok(echoed));
    });
}

#[test]
fn a_component_folds_a_topic_as_the_kernel_does() {
    each_seed(async || {
        let topic = Certificate::TOPIC;
        let reads = probing(&format!("\"database/read\" = [\"{topic}\"]"));
        let (sim, probe) = probed(locket(), CLOUD, &reads).await;
        let certificates = sim.operator().topic::<Certificate>();
        let certificate = |name: &str, chain: &str| Certificate {
            name: name.parse().expect("a hostname"),
            chain: chain.to_owned(),
        };
        for (name, chain) in [("a.example.org", "one"), ("b.example.org", "one")] {
            let set = certificates.set(&certificate(name, chain)).await;
            set.expect("appended");
        }
        let replaced = certificate("a.example.org", "two");
        let at = certificates.set(&replaced).await.expect("appended");
        let removed: Hostname = "b.example.org".parse().expect("a hostname");
        let newest = certificates.delete(&removed).await.expect("appended");
        let mut native = certificates.follow().await.expect("admitted");
        native.reach(newest).await.expect("admitted");
        let rows = native.table().iter().filter_map(|(key, event)| {
            let value = event.value.as_ref().map(schema::encode);
            Some((
                key?.to_owned(),
                u64::from(event.position),
                value.unwrap_or_default(),
            ))
        });
        let rows: Vec<(String, u64, Vec<u8>)> = rows.collect();
        let row = |name: &str| rows.iter().find(|(key, _, _)| key == name);
        let newest_a = (
            "a.example.org".to_owned(),
            u64::from(at),
            schema::encode(&replaced),
        );
        assert_eq!(row("a.example.org"), Some(&newest_a));
        assert!(row("b.example.org").is_none_or(|(_, _, value)| value.is_empty()));
        let fold = Fold {
            position: newest.into(),
        };
        let folded = sim.operator().call(&probe, fold).await;
        assert_eq!(folded, Ok(rows));
    });
}

#[test]
fn a_component_restarted_refolds_and_acts_on_the_newest_declaration() {
    each_seed(async || {
        let store = Name::from_static("store");
        let mut locket = locket();
        let linux = host(Platform::Aarch64Linux);
        locket.hosts.insert(store.clone(), linux);
        let sim = Sim::new(locket).await;
        sim.host(&store).stop().await;
        let mut serials = Vec::new();
        for _ in 0..2 {
            sim.change(&store);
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
