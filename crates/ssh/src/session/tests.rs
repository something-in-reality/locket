use identity::{Host, Root, Seed};
use russh::ChannelId;
use russh::keys::PrivateKey;
use russh::server::{self, Auth, ChannelOpenHandle, VerifiedPublicKey};

use super::*;

fn host(name: &str) -> Seed<Host> {
    Seed::<Root>::generate()
        .child(&"dev".parse().expect("a name"))
        .child(&name.parse().expect("a name"))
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
/// key of `admitted`, offering russh's key exchanges.
fn serve(presented: &Seed<Host>, admitted: &Seed<Host>) -> tokio::io::DuplexStream {
    serve_offering(presented, admitted, Preferred::DEFAULT.kex)
}

/// Returns a stream to an [`Echo`] as [`serve`] does, offering the key exchanges `kex`.
fn serve_offering(
    presented: &Seed<Host>,
    admitted: &Seed<Host>,
    kex: Cow<'static, [kex::Name]>,
) -> tokio::io::DuplexStream {
    let presented = Keys::from(presented);
    let host = PrivateKey::from_openssh(&*presented.host_private().expect("a key"))
        .expect("an OpenSSH key");
    let config = server::Config {
        keys: vec![host],
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        preferred: Preferred {
            kex,
            ..Preferred::DEFAULT
        },
        ..server::Config::default()
    };
    let echo = Echo {
        user: Keys::from(admitted).user_key().public_key().clone(),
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
    let session = Session::connect(serve(&seed, &seed), &Keys::from(&seed), "dyl")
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
    let refused = Session::connect(serve(&other, &seed), &Keys::from(&seed), "dyl")
        .await
        .expect_err("another host key");
    assert!(matches!(refused, Error::HostKey), "{refused:?}");
}

// A user key the host does not authorize is refused, naming the user.
#[tokio::test]
async fn an_unauthorized_user_key_is_refused() {
    let (seed, other) = (host("dev-3"), host("dev-3"));
    let refused = Session::connect(serve(&seed, &other), &Keys::from(&seed), "dyl")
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
    let session = Session::connect(serve(&seed, &seed), &Keys::from(&seed), "dyl")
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

/// A client's handler that accepts any host key and keeps the key exchange its session
/// negotiated.
struct Negotiated(Arc<std::sync::Mutex<Option<kex::Name>>>);

impl client::Handler for Negotiated {
    type Error = russh::Error;

    async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn kex_done(
        &mut self,
        _: Option<&[u8]>,
        names: &russh::Names,
        _: &mut client::Session,
    ) -> Result<(), Self::Error> {
        *self.0.lock().expect("the negotiated key exchange") = Some(names.kex);
        Ok(())
    }
}

// A session negotiates `mlkem768x25519-sha256` with a host that prefers X25519, and is refused by
// a host that offers X25519 alone.
#[tokio::test]
async fn a_session_takes_the_hybrid_key_exchange_alone() {
    let seed = host("dev-3");
    let x25519_first = [
        kex::CURVE25519,
        kex::MLKEM768X25519_SHA256,
        kex::EXTENSION_SUPPORT_AS_SERVER,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
    ];
    let stream = serve_offering(&seed, &seed, Cow::Owned(x25519_first.to_vec()));
    let negotiated = Arc::new(std::sync::Mutex::new(None));
    let handler = Negotiated(Arc::clone(&negotiated));
    let handle = client::connect_stream(Arc::new(config()), stream, handler)
        .await
        .expect("a session");
    let taken = *negotiated.lock().expect("the negotiated key exchange");
    assert_eq!(taken, Some(kex::MLKEM768X25519_SHA256));
    assert_eq!(
        taken.map(|name| name.as_ref().to_owned()),
        Some("mlkem768x25519-sha256".to_owned())
    );
    drop(handle);

    let x25519_alone = [
        kex::CURVE25519,
        kex::EXTENSION_SUPPORT_AS_SERVER,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
    ];
    let stream = serve_offering(&seed, &seed, Cow::Owned(x25519_alone.to_vec()));
    let refused = Session::connect(stream, &Keys::from(&seed), "dyl")
        .await
        .expect_err("no common key exchange");
    assert!(matches!(refused, Error::Handshake(_)), "{refused:?}");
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
    let ran = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let read = runtime.block_on(async {
            let mut stream = threaded(input).expect("a stream");
            let mut read = [0; 3];
            stream.read_exact(&mut read).await.map(|_| read)
        });
        drop(runtime);
        read
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ran.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "expected the read and the runtime's shutdown within 10 s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(&ran.join().expect("the thread").expect("a read"), b"ssh");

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
