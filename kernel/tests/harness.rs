//! The test locket's own behaviour: the wire between its kernels, `locket:kernel`, routing to
//! native handlers, the paused clock and the fake programs.

use std::time::Duration;

use kernel::Clock as _;
use kernel::Proc as _;
use kernel::proc::Command;
use kernel::test::{EPOCH, Locket, Output, Paused, Programs};
use locket::declaration::Hosts;
use locket::kernel::{NAME, Request, Response, State};
use locket::{Client as _, Error, Interface, Principal};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// The package of the test's native handler.
const ECHO: &str = "acme:echo@1";

/// Returns a locket of hosts `one` and `two`, with a native handler of [`ECHO`] on `two` that
/// answers the principal and the request.
async fn locket() -> Locket {
    let echo = |principal: Principal, request: Vec<u8>| async move {
        let mut response = principal.to_string().into_bytes();
        response.push(b' ');
        response.extend(request);
        locket::Result::Ok(response)
    };
    Locket::builder()
        .seed(1)
        .host("one")
        .host("two")
        .native("echo", Hosts::Named(vec!["two".into()]), ECHO, echo)
        .build()
        .await
}

#[tokio::test(start_paused = true)]
async fn the_operator_reads_a_hosts_status_over_the_wire() {
    let locket = locket().await;
    locket.running().await;
    let response = locket
        .operator()
        .send_to(NAME, Some("two"), &Request::Status)
        .await;
    let Ok(Response::Status(status)) = response else {
        panic!("a status: {response:?}");
    };
    assert_eq!(status.host, "two");
    assert_eq!(status.declaration, None);
    let components: Vec<_> = status
        .components
        .iter()
        .map(|c| (c.name.as_str(), &c.state))
        .collect();
    assert_eq!(components, [("echo", &State::Running)]);
    assert_eq!(
        locket.host("one").declaration().as_deref(),
        Some(locket.declaration())
    );
}

#[tokio::test(start_paused = true)]
async fn the_operator_reaches_a_handler_by_its_package() {
    let locket = locket().await;
    let response = locket
        .operator()
        .send_bytes(ECHO, Interface::Client, b"hi".to_vec())
        .await;
    assert_eq!(response.as_deref(), Ok(&b"operator hi"[..]));
}

#[tokio::test(start_paused = true)]
async fn a_partition_makes_a_peer_retry_until_it_heals() {
    let locket = locket().await;
    let (operator, two) = (locket.operator().id(), locket.host("two").id());
    locket.network().partition(operator, two);
    let response = locket
        .operator()
        .send_bytes(ECHO, Interface::Client, Vec::new())
        .await;
    assert!(matches!(response, Err(Error::Retry(_))), "{response:?}");
    locket.network().heal(operator, two);
    let response = locket
        .operator()
        .send_bytes(ECHO, Interface::Client, Vec::new())
        .await;
    assert_eq!(response.as_deref(), Ok(&b"operator "[..]));
}

#[tokio::test(start_paused = true)]
async fn a_host_is_refused_a_package_the_declaration_does_not_grant_it() {
    let locket = locket().await;
    let response = locket
        .host("one")
        .send_bytes(ECHO, Interface::Client, Vec::new())
        .await;
    assert!(matches!(response, Err(Error::Reject(_))), "{response:?}");
}

#[tokio::test(start_paused = true)]
async fn a_delayed_wire_takes_tokios_time() {
    let locket = locket().await;
    locket
        .network()
        .delay(Duration::from_secs(5)..Duration::from_secs(6));
    let start = tokio::time::Instant::now();
    let response = locket
        .operator()
        .send_bytes(ECHO, Interface::Client, Vec::new())
        .await;
    assert!(response.is_ok(), "{response:?}");
    assert!(start.elapsed() >= Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn the_paused_clock_reads_tokios_time() {
    let clock = Paused::new(EPOCH);
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(clock.now(), EPOCH + Duration::from_secs(3600));
    assert_eq!(clock.monotonic(), Duration::from_secs(3600));
}

#[tokio::test]
async fn a_fake_program_reads_its_input_and_writes_its_output() {
    let programs = Programs::default();
    programs.insert("rev", |command: Command, mut input: Vec<u8>| async move {
        input.reverse();
        Output {
            stdout: input,
            stderr: command.arguments.join(" ").into_bytes(),
            status: 3,
        }
    });
    let command = Command {
        program: "rev".into(),
        arguments: vec!["-v".into()],
        environment: Vec::new(),
        directory: None,
    };
    let mut process = programs.spawn(command).expect("`rev` is a program");
    process
        .stdin
        .write_all(b"abc")
        .await
        .expect("standard input is written");
    drop(process.stdin);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    process
        .stdout
        .read_to_end(&mut stdout)
        .await
        .expect("standard output is read");
    process
        .stderr
        .read_to_end(&mut stderr)
        .await
        .expect("standard error is read");
    assert_eq!((stdout, stderr), (b"cba".to_vec(), b"-v".to_vec()));
    assert_eq!(process.status.await.expect("an exit status"), 3);
    let missing = Command {
        program: "cat".into(),
        arguments: Vec::new(),
        environment: Vec::new(),
        directory: None,
    };
    assert!(programs.spawn(missing).is_err());
}
