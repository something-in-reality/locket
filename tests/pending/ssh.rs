//! `ssh` on the test locket, each test named as the rule it states. The operator opens a session
//! as the command does, `ssh` runs on every host, and the principal `command` is placed on `one`
//! alone; sshd is a program that echoes its standard input, and exits with status 255 where the
//! input ends with `fail`.

use std::io;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt as _;
use futures::stream::BoxStream;
use kernel::test::{Locket, Output};
use kernel::{Kernel, Message};
use schema::declaration::World;
use schema::native::{KERNEL, Request as _, SSH};
use schema::ssh::Open;
use schema::{Error, Name};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio_util::io::{ReaderStream, StreamReader};

/// Returns the locket, the principal `command` placed on `one` and running on `one` and `three`.
async fn built() -> Locket {
    let world = World {
        imports: vec![Open::INTERFACE.to_owned()],
        exports: Vec::new(),
    };
    Locket::builder()
        .host("one")
        .host("two")
        .host("three")
        .principal("command", &["one", "three"], world)
        .edit("command", |command| command.hosts.truncate(1))
        .program(
            &ssh::sshd().display().to_string(),
            |_, stdout: Vec<u8>| async move {
                let status = if stdout.ends_with(b"fail") { 255 } else { 0 };
                Output {
                    stdout,
                    status,
                    ..Output::default()
                }
            },
        )
        .build()
        .await
}

/// Returns the running operator's kernel of `locket`.
async fn operator(locket: &Locket) -> Kernel {
    let directories = locket.directories("operator");
    let operator = locket.operator([], directories).await;
    let operator = operator
        .start()
        .await
        .expect("the operator's kernel starts");
    operator
        .declare(locket.sign(locket.declaration()))
        .expect("the operator's kernel applies the declaration");
    operator
}

/// Opens a session with the sshd of `two` through `kernel`, the operator's: the request's
/// stream and the response's, as one stream.
async fn open(
    kernel: &Kernel,
) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + 'static, Error> {
    let (input, writer) = tokio::io::simplex(64 * 1024);
    let pipe: BoxStream<'static, schema::Result<Bytes>> =
        Box::pin(ReaderStream::new(input).map_err(|error| Error::Retry(format!("input: {error}"))));
    let request = Message {
        value: Open,
        streams: vec![pipe],
    };
    let (two, ssh) = (Name::from_static("two"), Name::from_static(SSH));
    let sender = Name::from_static(KERNEL);
    let response = kernel
        .request::<Open>(&sender, Some(&two), &ssh, request)
        .await?;
    let output = response.streams.into_iter().next();
    let output = output.ok_or_else(|| Error::Reject("no session stream".into()))?;
    let reader = StreamReader::new(output.map_err(io::Error::other));
    Ok(tokio::io::join(reader, writer))
}

/// Returns what `future` returns, within ten seconds.
async fn within<T>(future: impl Future<Output = T>) -> T {
    let ended = tokio::time::timeout(Duration::from_secs(10), future).await;
    ended.expect("within ten seconds")
}

/// Sends `sent` on a session from the operator to `two` and ends it, and returns what came back
/// and how the session ended.
async fn echoed(kernel: &Kernel, sent: &[u8]) -> (Vec<u8>, io::Result<usize>) {
    let session = within(open(kernel)).await;
    let mut session = session.expect("a session");
    within(session.write_all(sent))
        .await
        .expect("the input is written");
    within(session.shutdown()).await.expect("the input ends");
    let mut read = Vec::new();
    let ended = within(session.read_to_end(&mut read)).await;
    (read, ended)
}

#[tokio::test(flavor = "multi_thread")]
async fn bytes_sent_on_a_session_come_back_in_order() {
    let locket = built().await;
    let operator = operator(&locket).await;
    let sent: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    let (read, ended) = echoed(&operator, &sent).await;
    ended.expect("the session ends cleanly");
    assert!(read == sent, "the output differs from the input");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_with_an_error_where_sshd_exits_other_than_cleanly() {
    let locket = built().await;
    let operator = operator(&locket).await;
    let (read, ended) = echoed(&operator, b"fail").await;
    assert!(ended.is_err(), "{ended:?}");
    assert_eq!(read, b"fail");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_the_declaration_does_not_place_the_sender_on_is_refused() {
    let locket = built().await;
    let (two, ssh) = (Name::from_static("two"), Name::from_static(SSH));
    let command = Name::from_static("command");
    for host in ["one", "three"] {
        let kernel = locket.host(host);
        let (input, _writer) = tokio::io::simplex(1024);
        let pipe: BoxStream<'static, schema::Result<Bytes>> =
            Box::pin(ReaderStream::new(input).map_err(|_| Error::Retry("".into())));
        let request = Message {
            value: Open,
            streams: vec![pipe],
        };
        let opened = within(kernel.request::<Open>(&command, Some(&two), &ssh, request)).await;
        if host == "one" {
            assert!(opened.is_ok(), "{:?}", opened.err());
        } else {
            assert!(
                matches!(opened, Err(Error::Reject(_))),
                "{:?}",
                opened.err()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_connection_ends_the_session_with_an_error() {
    let locket = built().await;
    let operator = operator(&locket).await;
    let two = locket.host("two");
    let mut session = within(open(&operator)).await.expect("a session");
    within(session.write_all(b"before the cut"))
        .await
        .expect("the input is written");
    within(locket.network().carried(14, 0)).await;
    locket.network().partition(operator.id(), two.id());
    let mut read = Vec::new();
    let ended = within(session.read_to_end(&mut read)).await;
    assert!(ended.is_err(), "{ended:?}");
}
