//! The test locket's own behaviour: the wire between its kernels, the signed declaration, routing
//! to native handlers and protocols, the paused clock and the fake programs.

use std::time::Duration;

use kernel::Clock as _;
use kernel::Proc as _;
use kernel::proc::Command;
use kernel::test::{EPOCH, Locket, Output, Paused, Programs};
use locket::declaration::Line;
use locket::kernel::{Declare, State};
use locket::native::Client as _;
use locket::{Client as _, Error, Import, Interface, Principal, native};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// The package of the test's native handler.
const ECHO: &str = "acme:echo@1";

/// The package of the test's native protocol.
const PIPE: &str = "acme:pipe@1";

/// The ALPN of the test's native protocol.
const PIPE_ALPN: &[u8] = b"acme/pipe/1";

/// Returns a locket of hosts `one` and `two`, with `echo` on `two`, which answers the principal,
/// the import and the request, and serves [`PIPE`], which writes back what it reads after the
/// principal; and `caller` on `one`, which imports both, and `stranger` on `one`, which imports
/// neither. Its host `three` is started without the declaration.
async fn locket() -> Locket {
    let echo = |principal: Principal, import: Import, request: Vec<u8>| async move {
        let mut response = format!("{principal} {}/{} ", import.package, import.interface);
        response.push_str(&String::from_utf8_lossy(&request));
        locket::Result::Ok(response.into_bytes())
    };
    let pipe = |principal: Principal, stream: kernel::Stream| async move {
        let kernel::Stream { mut send, mut recv } = stream;
        let written = send.write_all(principal.to_string().as_bytes()).await;
        if written.is_ok() {
            drop(tokio::io::copy(&mut recv, &mut send).await);
        }
    };
    let client = |package: &str| Line {
        package: package.into(),
        interface: Interface::Client,
    };
    Locket::builder()
        .seed(1)
        .host("one")
        .host("two")
        .undeclared("three")
        .native("echo", &["two"], ECHO, echo)
        .serve("echo", &["two"], PIPE, PIPE_ALPN, pipe)
        .client("caller", &["one"], &[client(ECHO), client(PIPE)])
        .client("stranger", &["one"], &[])
        .build()
        .await
}

#[tokio::test(start_paused = true)]
async fn each_host_runs_what_the_declaration_places_on_it() {
    let locket = locket().await;
    locket.running().await;
    let status = locket.host("two").status();
    assert_eq!(status.host, "two");
    assert_eq!(status.serial, Some(1));
    let components: Vec<_> = status.components.iter().collect();
    let running = State::Running;
    assert_eq!(
        components,
        [
            (&"echo".to_owned(), &running),
            (&"kernel".to_owned(), &running),
        ]
    );
    assert_eq!(
        locket.host("one").declaration().as_deref(),
        Some(locket.declaration())
    );
}

#[tokio::test(start_paused = true)]
async fn a_component_reaches_a_handler_by_its_package_with_its_import() {
    let locket = locket().await;
    let caller = locket.host("one").native("caller");
    let response = caller
        .send_bytes(ECHO, Interface::Client, b"hi".to_vec())
        .await;
    let response = response.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    assert_eq!(
        response.as_deref(),
        Ok("component:caller@one acme:echo@1/client hi")
    );
}

#[tokio::test(start_paused = true)]
async fn a_component_is_refused_a_package_its_world_does_not_import() {
    let locket = locket().await;
    let stranger = locket.host("one").native("stranger");
    let response = stranger
        .send_bytes_to("echo", Some("two"), ECHO, Vec::new())
        .await;
    assert!(matches!(response, Err(Error::Reject(_))), "{response:?}");
}

#[tokio::test(start_paused = true)]
async fn a_native_protocol_is_admitted_by_its_package() {
    let locket = locket().await;
    let caller = locket.host("one").native("caller");
    let stream = caller.open("two", PIPE_ALPN).await;
    let kernel::Stream { mut send, mut recv } = stream.expect("the stream is admitted");
    send.write_all(b" piped").await.expect("the stream is written");
    drop(send);
    let mut read = String::new();
    recv.read_to_string(&mut read)
        .await
        .expect("the stream is read");
    assert_eq!(read, "component:caller@one piped");
    let stranger = locket.host("one").native("stranger");
    let refused = stranger.open("two", PIPE_ALPN).await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
}

#[tokio::test(start_paused = true)]
async fn a_declaration_applies_only_signed_and_newer() {
    let locket = locket().await;
    let two = locket.host("two");
    let mut newer = locket.declaration().clone();
    newer.serial = 2;
    let mut forged = locket.sign(&newer);
    forged.signature[0] ^= 1;
    assert!(matches!(two.declare(forged), Err(Error::Reject(_))));
    let kernel = locket.host("one").native(native::KERNEL);
    let declared = kernel
        .send_to(native::KERNEL, Some("two"), Declare(locket.sign(&newer)))
        .await;
    assert_eq!(declared, Ok(()));
    assert_eq!(two.status().serial, Some(2));
    let older = locket.sign(locket.declaration());
    assert!(matches!(two.declare(older), Err(Error::Reject(_))));
}

#[tokio::test(start_paused = true)]
async fn the_declaration_held_is_taken_again_and_another_of_its_serial_refused() {
    let locket = locket().await;
    let two = locket.host("two");
    let held = locket.sign(locket.declaration());
    assert_eq!(two.declare(held), Ok(()));
    assert_eq!(two.declaration().as_deref(), Some(locket.declaration()));
    let mut other = locket.declaration().clone();
    other.locket = "other".into();
    let refused = two.declare(locket.sign(&other));
    let reason = "the declaration's serial is not above the one held";
    assert_eq!(refused, Err(Error::Reject(reason.into())));
    assert_eq!(two.declaration().as_deref(), Some(locket.declaration()));
}

#[tokio::test(start_paused = true)]
async fn an_undeclared_host_waits_for_a_declaration_from_a_peer() {
    let locket = locket().await;
    let three = locket.host("three");
    assert_eq!(three.declaration(), None);
    assert_eq!(three.status().serial, None);
    let kernel = locket.host("one").native(native::KERNEL);
    let signed = locket.sign(locket.declaration());
    let declared = kernel
        .send_to(native::KERNEL, Some("three"), Declare(signed))
        .await;
    assert_eq!(declared, Ok(()));
    assert_eq!(three.status().serial, Some(1));
}

#[tokio::test(start_paused = true)]
async fn a_partition_ends_a_stream_in_flight() {
    let locket = locket().await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let caller = locket.host("one").native("caller");
    let stream = caller.open("two", PIPE_ALPN).await;
    let kernel::Stream { mut send, mut recv } = stream.expect("the stream is admitted");
    let mut principal = vec![0; "component:caller@one".len()];
    recv.read_exact(&mut principal)
        .await
        .expect("the principal is read");
    locket.network().partition(one, two);
    let mut rest = Vec::new();
    assert!(recv.read_to_end(&mut rest).await.is_err());
    assert!(send.write_all(b"more").await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_partition_makes_a_peer_retry_until_it_heals() {
    let locket = locket().await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let caller = locket.host("one").native("caller");
    locket.network().partition(one, two);
    let response = caller.send_bytes(ECHO, Interface::Client, Vec::new()).await;
    assert!(matches!(response, Err(Error::Retry(_))), "{response:?}");
    locket.network().heal(one, two);
    let response = caller.send_bytes(ECHO, Interface::Client, Vec::new()).await;
    assert!(response.is_ok(), "{response:?}");
}

#[tokio::test(start_paused = true)]
async fn a_delayed_wire_takes_tokios_time() {
    let locket = locket().await;
    locket
        .network()
        .delay(Duration::from_secs(5)..Duration::from_secs(6));
    let caller = locket.host("one").native("caller");
    let start = tokio::time::Instant::now();
    let response = caller.send_bytes(ECHO, Interface::Client, Vec::new()).await;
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
