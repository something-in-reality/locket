//! `ssh` on the test locket, each test named as the rule it states. The command runs on `one`,
//! `ssh` on `two`, and nothing on `three`; sshd is a program that echoes its standard input, and
//! exits with status 255 where the input ends with `fail`.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use identity::{Root, Seed};
use kernel::test::{Locket, Output, Programs};
use kernel::{Message, Native};
use locket::declaration::Declaration;
use locket::{Error, Principal, native};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// The command's component, which sends sessions and handles nothing.
struct Command;

impl Native for Command {
    fn name(&self) -> &str {
        native::LOCKET
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async { Err(Error::Reject("the command handles nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the locket, and the directory of `ssh`'s files, which it holds while it runs.
async fn built() -> (Locket, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("a directory");
    let seed = Seed::<Root>::generate()
        .child(&"test".parse().expect("a name"))
        .child(&"two".parse().expect("a name"));
    let programs = Programs::default();
    let server = ssh::Server::new(directory.path(), &ssh::Keys::from(&seed), programs.clone());
    let server = server.expect("a server");
    programs.insert(&server.sshd().program, |_, stdout: Vec<u8>| async move {
        let status = if stdout.ends_with(b"fail") { 255 } else { 0 };
        Output {
            stdout,
            status,
            ..Output::default()
        }
    });
    let locket = Locket::builder()
        .host("one")
        .host("two")
        .host("three")
        .native(&["one"], native::locket(), |_| Command)
        .native(&["two"], native::ssh(), move |_| server.clone())
        .build()
        .await;
    (locket, directory)
}

/// Returns what `future` returns, within ten seconds.
async fn within<T>(future: impl Future<Output = T>) -> T {
    let ended = tokio::time::timeout(Duration::from_secs(10), future).await;
    ended.expect("within ten seconds")
}

/// Sends `sent` on a session from `one` to `two` and ends it, and returns what came back and how
/// the session ended.
async fn echoed(locket: &Locket, sent: &[u8]) -> (Vec<u8>, std::io::Result<usize>) {
    let session = within(ssh::open(locket.host("one"), "two")).await;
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
    let (locket, _directory) = built().await;
    let sent: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    let (read, ended) = echoed(&locket, &sent).await;
    ended.expect("the session ends cleanly");
    assert!(read == sent, "the output differs from the input");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_with_an_error_where_sshd_exits_other_than_cleanly() {
    let (locket, _directory) = built().await;
    let (read, ended) = echoed(&locket, b"fail").await;
    assert!(ended.is_err(), "{ended:?}");
    assert_eq!(read, b"fail");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_the_declaration_does_not_place_the_sender_on_is_refused() {
    let (locket, _directory) = built().await;
    let refused = within(ssh::open(locket.host("three"), "two")).await;
    let refused = refused.err().expect("a session from `three` is refused");
    assert!(
        matches!(&refused, ssh::Error::Open { host, source: Error::Reject(_) } if host == "two"),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_connection_ends_the_session_with_an_error() {
    let (locket, _directory) = built().await;
    let (one, two) = (locket.host("one"), locket.host("two"));
    let mut session = within(ssh::open(one, "two")).await.expect("a session");
    within(session.write_all(b"before the cut"))
        .await
        .expect("the input is written");
    within(locket.network().carried(14, 0)).await;
    locket.network().partition(one.id(), two.id());
    let mut read = Vec::new();
    let ended = within(session.read_to_end(&mut read)).await;
    assert!(ended.is_err(), "{ended:?}");
}
