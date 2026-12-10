use identity::{Locket, Name, Root, Seed};
use russh::ChannelId;
use russh::keys::PrivateKey;
use russh::server::{self, Auth, ChannelOpenHandle, VerifiedPublicKey};

use super::*;

/// Returns a new locket, whose host `dev-3` the tests reach.
fn host(_: &str) -> Seed<Locket> {
    Seed::<Root>::generate().child(&"dev".parse().expect("a name"))
}

/// Returns the name of the host the tests reach.
fn name() -> Name {
    "dev-3".parse().expect("a name")
}

/// A server standing in for a host's sshd: it presents `host`, admits the user key `user`
/// alone, echoes a command's input to its output, and at the input's end writes the command to
/// standard error and exits 3.
struct Echo {
    user: PublicKey,
    command: Vec<u8>,
}

impl server::Handler for Echo {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(if key.public_key.key_data() == self.user.key_data() {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<server::Msg>,
        reply: ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.command = command.to_vec();
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, data.to_vec())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.extended_data(channel, STDERR, self.command.clone())?;
        session.exit_status_request(channel, 3)?;
        session.eof(channel)?;
        session.close(channel)
    }
}

/// Returns a stream to an [`Echo`] presenting the host key of `presented` and admitting the user
/// key of `admitted`.
fn serve(presented: &Seed<Locket>, admitted: &Seed<Locket>) -> tokio::io::DuplexStream {
    let presented = ServerKeys::new(&presented.child(&name()), admitted.id());
    let host = PrivateKey::from_openssh(&*presented.host_private().expect("a key"))
        .expect("an OpenSSH key");
    let config = server::Config {
        keys: vec![host],
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..server::Config::default()
    };
    let echo = Echo {
        user: ClientKeys::new(admitted, &name())
            .operator_key()
            .public_key()
            .clone(),
        command: Vec::new(),
    };
    let (client, server) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move {
        if let Ok(running) = server::run_stream(Arc::new(config), server, echo).await {
            // The session ends with an error when the client disconnects.
            let _ = running.await;
        }
    });
    client
}

// A command's input reaches it byte for byte and its output comes back the same, its standard
// error apart; its words arrive quoted for the shell, and its status is the session's.
#[tokio::test]
async fn a_command_carries_bytes_as_they_are_and_returns_its_status() {
    let seed = host("dev-3");
    let session = Session::connect(serve(&seed, &seed), &ClientKeys::new(&seed, &name()), "dyl")
        .await
        .expect("a session");
    let input: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    let argv = ["tar".to_owned(), "-x".to_owned(), "a b".to_owned()];
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let exit = session
        .exec(&argv, &input[..], &mut stdout, &mut stderr)
        .await
        .expect("an exit");
    assert_eq!(exit.code(), 3);
    assert!(stdout == input, "the output differs from the input");
    assert_eq!(stderr, b"tar -x 'a b'");
    session.close().await.expect("a close");
}

// A host whose key is not the one its seed derives is refused before any user authenticates.
#[tokio::test]
async fn another_host_key_is_refused() {
    let (seed, other) = (host("dev-3"), host("dev-3"));
    let refused = Session::connect(
        serve(&other, &seed),
        &ClientKeys::new(&seed, &name()),
        "dyl",
    )
    .await
    .expect_err("another host key");
    assert!(matches!(refused, Error::HostKey), "{refused:?}");
}

// A user key the host does not authorize is refused, naming the user.
#[tokio::test]
async fn an_unauthorized_user_key_is_refused() {
    let (seed, other) = (host("dev-3"), host("dev-3"));
    let refused = Session::connect(
        serve(&seed, &other),
        &ClientKeys::new(&seed, &name()),
        "dyl",
    )
    .await
    .expect_err("another user key");
    assert!(
        matches!(&refused, Error::Refused { user } if user == "dyl"),
        "{refused:?}"
    );
}

// A command the host refuses to start is a failure, not an exit.
#[tokio::test]
async fn a_refused_request_is_an_error() {
    let seed = host("dev-3");
    let session = Session::connect(serve(&seed, &seed), &ClientKeys::new(&seed, &name()), "dyl")
        .await
        .expect("a session");
    let refused = session
        .exec(
            &[],
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
        )
        .await
        .expect_err("a refused shell");
    assert!(matches!(refused, Error::Request), "{refused:?}");
}

// A command's exit is the code a shell reports: its status, or 128 plus its signal's number.
#[test]
fn an_exit_is_the_code_a_shell_reports() {
    assert_eq!(Exit::Status(0).code(), 0);
    assert_eq!(Exit::Status(75).code(), 75);
    assert_eq!(Exit::Status(256).code(), 255);
    assert_eq!(Exit::Signal(Sig::INT).code(), 130);
    assert_eq!(Exit::Signal(Sig::TERM).code(), 143);
    assert_eq!(Exit::Signal(Sig::Custom("WINCH".to_owned())).code(), 255);
}

// A disabled control character is SSH's 255, any other its own value.
#[test]
fn a_disabled_control_character_is_encoded_as_ssh_encodes_it() {
    assert_eq!(control(VDISABLE), SSH_VDISABLE);
    assert_eq!(control(0x7f), 0x7f);
    assert_eq!(control(0x03), 0x03);
}

// A read of the threaded input returns what was written while the input stays open, and the
// runtime then shuts down at once; the input's end ends the stream.
#[test]
fn threaded_input_never_holds_the_runtime() {
    use std::io::Write as _;
    use tokio::io::AsyncReadExt as _;

    let (input, mut held) = io::pipe().expect("a pipe");
    held.write_all(b"ssh").expect("a write");
    let (ran, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let read = runtime.block_on(async {
            let mut stream = threaded(input).expect("a stream");
            let mut read = [0; 3];
            stream.read_exact(&mut read).await.map(|_| read)
        });
        drop(runtime);
        ran.send(read).expect("the test waits");
    });
    let read = done
        .recv_timeout(Duration::from_secs(10))
        .expect("the read and the runtime's shutdown within 10 s");
    assert_eq!(&read.expect("a read"), b"ssh");

    let (input, mut held) = io::pipe().expect("a pipe");
    held.write_all(b"end").expect("a write");
    drop(held);
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let read = runtime.block_on(async {
        let mut read = Vec::new();
        let mut stream = threaded(input).expect("a stream");
        stream.read_to_end(&mut read).await.map(|_| read)
    });
    assert_eq!(read.expect("the input to its end"), b"end");
}
