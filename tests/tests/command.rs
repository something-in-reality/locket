//! The `locket` command on the simulation, each test named as the rule it states.
//!
//! The command runs in process as its library on the machine the simulation gives it, the Mac
//! `laptop`: its kernel is the simulation's operator on the network in memory, its programs and
//! vendors the stand-ins'. The hosts the files state wait for a declaration.

use std::assert_matches;
use std::path::PathBuf;

use locket_cli::{Address, Consent, Exit, Operator, Refusal, Within, watch};
use locket_test::{Op, Sim, expect};
use schema::Name;
use schema::declaration::{Platform, Setting, Signed};
use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, built};

/// The canonical locket with no host of the log.
const LOGLESS: &str = r#"
[locket]
name = "test"

[hosts.cloud]
platform = "aarch64-linux"
roles = ["object", "edge"]
modules = ["base"]
users = []
"#;

/// The canonical locket, its host `cloud` a machine Google Cloud makes, and the user `dyl` on
/// the Mac.
const MADE: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = ["dyl"]

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
machine = { google-cloud = { account = "acme", zone = "australia-southeast1-b", machine-type = "c4a-standard-1" } }
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// The canonical locket with the user `dyl` on the Mac.
const USERS: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = ["dyl"]

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []
"#;

/// The locket `one` of a chain.
const ONE: &str = r#"
[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []
"#;

/// The locket `two` of a chain.
const TWO: &str = r#"
[hosts.york]
platform = "aarch64-linux"
roles = ["log"]
modules = ["base"]
users = []
"#;

/// Returns the directory of the locket's files.
fn files(sim: &Sim) -> PathBuf {
    sim.directory().join("command/locket")
}

/// Returns the directory a locket's state is in, from the state directory `state`.
fn state(sim: &Sim, locket: &str) -> PathBuf {
    sim.directory().join("command/state/state").join(locket)
}

/// Returns the operator of the locket the files state, found as `within` finds it.
async fn operator(sim: &Sim, within: &Within, locket: Option<&Name>) -> anyhow::Result<Operator> {
    let machine = sim.command("state");
    let address = within.address(&machine, locket).await?;
    Ok(Operator::new(
        &schema::test::root(sim.seed()),
        address,
        machine,
    ))
}

/// Writes the membership of the machine the command runs on: a host of `locket`.
fn member(sim: &Sim, locket: &str, host: &str) {
    let file = sim.directory().join("command/etc/locket/host.toml");
    std::fs::create_dir_all(file.parent().expect("a directory")).expect("the directory");
    std::fs::write(file, format!("locket = \"{locket}\"\nhost = \"{host}\"\n")).expect("the file");
}

/// Runs `status` of the operator, from the files `within` finds.
async fn status(sim: &Sim, within: &Within) -> (anyhow::Result<Exit>, String) {
    let mut out = Vec::new();
    let exit = async {
        let operator = operator(sim, within, None).await?;
        watch::status(&operator, watch::Shown::default(), &mut out).await
    }
    .await;
    let text = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
    (exit, text)
}

/// Returns the lines of `text` that `keep` selects, but the grant of the edge, which states the
/// free ports of loopback it listens on.
fn stable(text: &str, keep: impl Fn(&str) -> bool) -> String {
    let lines = text
        .lines()
        .filter(|line| !line.starts_with("+ reverse-proxy reaches"));
    lines
        .filter(|line| keep(line))
        .map(|line| format!("{line}\n"))
        .collect()
}

/// Returns `error`'s refusal.
fn refusal(error: anyhow::Error) -> Refusal {
    error.downcast::<Refusal>().expect("a refusal")
}

#[tokio::test(start_paused = true)]
async fn diff_of_a_first_deploy_shows_the_declaration_and_what_is_built_and_changes_nothing() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let shown = sim.deploy(Consent::Diff).await;
    assert_matches!(shown.exit, Ok(Exit::Converged), "{}", shown.text);
    expect![[r#"
        + host cloud: aarch64-linux, made by `google-cloud` in `acme` { machine-type = "c4a-standard-1", zone = "australia-southeast1-b" }
        + host guest: aarch64-linux
        + host laptop: aarch64-darwin
        + component kernel: on cloud, guest, laptop
        + component log: on cloud, guest, laptop
        + component nix: on guest, laptop
        + component nix-darwin: on laptop
        + component nixos: on cloud, guest
        + component object: on cloud, guest, laptop
        + component proc: on cloud, guest, laptop
        + component reverse-proxy: on cloud
        + component secrets: on cloud, guest, laptop
        + component site: on cloud
        + component ssh: on cloud, guest, laptop
        + topic locket:build@1: keeps 30 days
        + topic locket:certificate@1: compacted: keeps the newest of each key
        + topic locket:declaration@2: keeps every event
        + topic locket:diagnostic@1: keeps 30 days
        + topic locket:status@2: compacted: keeps the newest of each key
        + topic locket:switch@2: keeps 30 days
        + nix reaches filesystem /nix/var/nix/gcroots write; proc nix, nix-store; topics locket:build@1 produce+read, locket:declaration@2 read+watch
        + nix-darwin reaches filesystem /nix/var/nix/gcroots write, /var/log/locket read; proc nix, nix-store, nix-env, readlink, launchctl; topics locket:declaration@2 watch, locket:switch@2 produce+read
        + nixos reaches filesystem /nix/store read, /nix/var/nix/gcroots write, /proc/sys/kernel/random read; proc nix, nix-store, nix-env, readlink, systemctl, systemd-run, journalctl, systemd-bless-boot; topics locket:declaration@2 watch, locket:switch@2 produce+read
        + secrets reaches filesystem /run/secrets write
        + site reaches nothing
        + google-cloud acme: machine cloud aarch64-linux { zone = "australia-southeast1-b", machine-type = "c4a-standard-1" }
        + cloudflare example.org: example.org -> cloud, once it is made
        + build app site: /nix/store/dpwr4m3frkjnzy0n4bmcyrd66kr74cgc-site.drv on aarch64-linux
        + build system of cloud: /nix/store/3j66va3v1jai8v16s7jh0hr3y56ryh5m-system-cloud-1.drv on aarch64-linux
        + build system of guest: /nix/store/3ld4qmacqz88jyindxdp4pz1w3smmhl6-system-guest-1.drv on aarch64-linux
        + build system of laptop: /nix/store/pc38ikzx72b0vzymvh9f7qv9nxpca5q1-system-laptop-1.drv on aarch64-darwin
        + bring in laptop: this Mac, its system built and activated here
    "#]].assert_eq(&stable(&shown.text, |_| true));
    for host in [GUEST, LAPTOP] {
        assert!(
            sim.kernel(&host).declaration().is_none(),
            "{host} holds none"
        );
    }
    assert!(sim.google().instances.is_empty(), "no machine is made");
    assert!(
        state(&sim, "test").is_dir(),
        "the operator's kernel started"
    );
}

#[tokio::test(start_paused = true)]
async fn a_refusal_of_the_files_is_shown_before_the_operator_s_kernel_starts() {
    let sim = Sim::builder(LOGLESS).undeclared().start().await;
    let shown = sim.deploy(Consent::Yes).await;
    assert_matches!(shown.exit, Err(Refusal::Manifest(manifest::Error::NoLogs)));
    assert!(
        !state(&sim, "test").exists(),
        "the operator's kernel never started"
    );
}

#[tokio::test(start_paused = true)]
async fn without_consent_nothing_outside_the_locket_changes() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let shown = sim.deploy(Consent::Ask).await;
    assert_matches!(shown.exit, Err(Refusal::Unasked | Refusal::Cancelled));
    for host in [GUEST, LAPTOP] {
        assert!(
            sim.kernel(&host).declaration().is_none(),
            "{host} holds none"
        );
    }
    assert!(sim.google().instances.is_empty(), "no machine is made");
}

#[tokio::test(start_paused = true)]
async fn a_first_deploy_publishes_serial_1_naming_each_system_and_a_failed_build_fails_it() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let derivation = built("system-guest-1", Platform::Aarch64Linux)
        .derivation
        .path;
    sim.nix().fail(&derivation);
    let shown = sim.deploy(Consent::Yes).await;
    assert_matches!(shown.exit, Ok(Exit::Failed), "{}", shown.text);
    assert_eq!(sim.events::<Signed>().await.len(), 1);
    let declaration = sim.declaration();
    assert_eq!(declaration.serial, 1);
    assert_eq!(
        declaration.hosts[&GUEST].system,
        Some(built("system-guest-1", Platform::Aarch64Linux))
    );
    assert_eq!(
        sim.kernel(&GUEST).declaration().map(|held| held.serial),
        Some(1)
    );
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_declaration_whose_build_was_rejected_is_signed_again_at_the_next_serial() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let derivation = built("system-guest-1", Platform::Aarch64Linux)
        .derivation
        .path;
    sim.nix().fail(&derivation);
    assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Failed));
    let again = sim.deploy(Consent::Yes).await;
    assert_matches!(again.exit, Ok(Exit::Failed), "{}", again.text);
    assert_eq!(sim.events::<Signed>().await.len(), 2);
    assert_eq!(sim.declaration().serial, 2);
}

#[tokio::test(start_paused = true)]
async fn a_command_from_a_state_directory_that_keeps_nothing_learns_the_declaration_from_a_host() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let deployed = sim.deploy(Consent::Yes).await;
    assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
    let shown = sim.status().await;
    assert_matches!(shown.exit, Ok(Exit::Converged), "{}", shown.text);
    expect![[r#"
        ✓ cloud: 1.0.0, serial 1, 9 of 9 components running
        ✓ guest: 1.0.0, serial 1, 8 of 8 components running
        ✓ laptop: 1.0.0, serial 1, 8 of 8 components running
    "#]]
    .assert_eq(&shown.text);
}

#[tokio::test(start_paused = true)]
async fn without_c_a_host_s_command_reaches_its_locket_by_the_host_s_membership() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let deployed = sim.deploy(Consent::Yes).await;
    assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
    member(&sim, "test", "cloud");
    let (exit, text) = status(&sim, &Within::Current(files(&sim))).await;
    assert_matches!(exit, Ok(Exit::Converged), "{text}");
    expect![[r#"
        ✓ cloud: 1.0.0, serial 1, 9 of 9 components running
        ✓ guest: 1.0.0, serial 1, 8 of 8 components running
        ✓ laptop: 1.0.0, serial 1, 8 of 8 components running
    "#]]
    .assert_eq(&text);
}

#[tokio::test(start_paused = true)]
async fn without_c_a_machine_reaches_only_the_locket_it_is_a_host_of_even_among_the_files() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let within = Within::Current(files(&sim));
    let unfound = operator(&sim, &within, None).await.expect_err("a refusal");
    assert_matches!(refusal(unfound), Refusal::Unfound);
    member(&sim, "test", "cloud");
    let other = Name::from_static("other");
    let foreign = operator(&sim, &within, Some(&other))
        .await
        .expect_err("a refusal");
    let Refusal::Foreign { named, member } = refusal(foreign) else {
        panic!("the locket named is foreign");
    };
    assert_eq!((named, member), (other, LOCKET));
    assert!(
        !state(&sim, "test").exists(),
        "the operator's kernel never started"
    );
}

#[tokio::test(start_paused = true)]
async fn a_chain_s_command_acts_on_the_locket_it_names() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    std::fs::remove_file(files(&sim).join("locket.toml")).expect("locket.toml is removed");
    sim.write("chain/one.toml", ONE);
    sim.write("chain/two.toml", TWO);
    let several = sim.deploy(Consent::Diff).await;
    assert_matches!(
        several.exit,
        Err(Refusal::Manifest(manifest::Error::Several(_)))
    );
    let one = Name::from_static("one");
    let mut out = Vec::new();
    let root = schema::test::root(sim.seed());
    let within = Within::Named(files(&sim));
    let machine = sim.command("state");
    let exit = locket_cli::deploy(&root, &within, Some(&one), machine, Consent::Diff, &mut out);
    assert_matches!(exit.await, Ok(Exit::Converged));
    let text = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
    expect![[r#"
        + host cloud: aarch64-linux
        + host guest: aarch64-linux
        + component kernel: on cloud, guest
        + component log: on cloud, guest
        + component nix: on guest
        + component nixos: on cloud, guest
        + component object: on cloud, guest
        + component proc: on cloud, guest
        + component reverse-proxy: on cloud
        + component secrets: on cloud, guest
        + component ssh: on cloud, guest
        + topic locket:build@1: keeps 30 days
        + topic locket:certificate@1: compacted: keeps the newest of each key
        + topic locket:declaration@2: keeps every event
        + topic locket:diagnostic@1: keeps 30 days
        + topic locket:status@2: compacted: keeps the newest of each key
        + topic locket:switch@2: keeps 30 days
        + nix reaches filesystem /nix/var/nix/gcroots write; proc nix, nix-store; topics locket:build@1 produce+read, locket:declaration@2 read+watch
        + nixos reaches filesystem /nix/store read, /nix/var/nix/gcroots write, /proc/sys/kernel/random read; proc nix, nix-store, nix-env, readlink, systemctl, systemd-run, journalctl, systemd-bless-boot; topics locket:declaration@2 watch, locket:switch@2 produce+read
        + secrets reaches filesystem /run/secrets write
        + build system of cloud: /nix/store/3j66va3v1jai8v16s7jh0hr3y56ryh5m-system-cloud-1.drv on aarch64-linux
        + build system of guest: /nix/store/3ld4qmacqz88jyindxdp4pz1w3smmhl6-system-guest-1.drv on aarch64-linux
    "#]].assert_eq(&stable(&text, |_| true));
    assert!(state(&sim, "one").is_dir());
}

#[tokio::test(start_paused = true)]
async fn a_sealed_file_a_host_reads_is_a_setting_of_its_placer_sealed_to_that_host_alone() {
    let cases = [
        (
            CLOUD,
            "modules/base/mail/secrets/resend-key.secret",
            "resend-key",
            None,
            "resend-key",
        ),
        (
            LAPTOP,
            "users/dyl/secrets/netrc.secret",
            "netrc",
            Some("dyl"),
            "dyl/netrc",
        ),
    ];
    for (host, file, name, user, setting) in cases {
        let sim = Sim::builder(USERS)
            .evaluate(&host, move |evaluation| {
                let user = user.map(|user| user.parse().expect("a user's name"));
                evaluation
                    .secrets
                    .insert(name.parse().expect("a secret's name"), user);
            })
            .undeclared()
            .start()
            .await;
        sim.write(file, "a secret");
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let declaration = sim.declaration();
        let secrets = &declaration.components["secrets"];
        assert!(secrets.runs_on(host.as_str()));
        let Setting::Sealed(sealed) = &secrets.settings[setting] else {
            panic!("the setting is sealed");
        };
        assert_eq!(sealed.keys().collect::<Vec<_>>(), [host.as_str()]);
        let locket = schema::test::root(sim.seed()).child(&LOCKET);
        let opened = |host: &Name| {
            let seed = locket.child(host);
            Setting::open(&seed, "secrets", setting, &sealed[host.as_str()]).ok()
        };
        assert_eq!(opened(&host).as_deref(), Some("a secret"));
        let other = if host == CLOUD { LAPTOP } else { CLOUD };
        assert_eq!(
            Setting::open(
                &locket.child(&other),
                "secrets",
                setting,
                &sealed[host.as_str()]
            )
            .ok(),
            None
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_hostname_s_record_waits_for_the_machine_its_provider_makes() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let shown = sim.deploy(Consent::Diff).await;
    assert_matches!(shown.exit, Ok(Exit::Converged), "{}", shown.text);
    expect![[r#"
        + cloudflare example.org: example.org -> cloud, once it is made
    "#]]
    .assert_eq(&stable(&shown.text, |line| line.contains("cloudflare")));
    assert!(sim.cloudflare().records.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_deploy_on_a_mac_the_files_name_brings_it_in_there_and_states_its_system_as_any_other() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let shown = sim.deploy(Consent::Yes).await;
    assert_matches!(shown.exit, Ok(Exit::Converged), "{}", shown.text);
    let brought = |line: &str| {
        ["bring in", "brought in", "activating"]
            .iter()
            .any(|of| line.contains(of))
    };
    expect![[r#"
        + bring in laptop: this Mac, its system built and activated here
        … laptop: building its system, then activating it through sudo
        ✓ laptop: brought in on /nix/store/z7asrw9nsykr0jl7ahp73ii7pkv8h4bl-system-laptop-1
    "#]]
    .assert_eq(&stable(&shown.text, brought));
    let system = sim.declaration().hosts[&LAPTOP]
        .system
        .clone()
        .expect("a system")
        .path;
    let ops = sim.machine(&LAPTOP).ops();
    assert_eq!(
        ops[..2],
        [Op::Profile(system.clone()), Op::Activated(system)]
    );
}

#[tokio::test(start_paused = true)]
async fn ssh_reaches_a_host_whose_log_does_not_answer() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let sim = Sim::builder(MADE).undeclared().start().await;
    let deployed = sim.deploy(Consent::Yes).await;
    assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
    sim.stop(&CLOUD).await;
    let operator = operator(&sim, &Within::Named(files(&sim)), None)
        .await
        .expect("the operator");
    let mut connection = locket_cli::ssh::connect(&operator, &GUEST)
        .await
        .expect("guest is reached");
    let sent = b"a session without the log";
    connection
        .stream
        .write_all(sent)
        .await
        .expect("the input is written");
    connection.stream.shutdown().await.expect("the input ends");
    let mut read = Vec::new();
    connection
        .stream
        .read_to_end(&mut read)
        .await
        .expect("the output ends");
    assert_eq!(read, sent);
}

#[tokio::test(start_paused = true)]
async fn two_status_run_at_once_beside_a_diff_from_one_state_directory() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let deployed = sim.deploy(Consent::Yes).await;
    assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
    let (diff, first, second) = tokio::join!(sim.deploy(Consent::Diff), sim.status(), sim.status());
    assert_matches!(diff.exit, Ok(Exit::Converged), "{}", diff.text);
    assert_matches!(first.exit, Ok(Exit::Converged), "{}", first.text);
    assert_matches!(second.exit, Ok(Exit::Converged), "{}", second.text);
}

#[tokio::test(start_paused = true)]
async fn the_files_ask_each_host_they_state() {
    let sim = Sim::builder(MADE).undeclared().start().await;
    let within = Within::Named(files(&sim));
    let address = within
        .address(&sim.command("state"), None)
        .await
        .expect("the address");
    assert_eq!(
        address,
        Address {
            locket: LOCKET,
            relay: None,
            hosts: vec![CLOUD, GUEST, LAPTOP],
        }
    );
}
