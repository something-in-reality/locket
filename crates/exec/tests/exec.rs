//! exec in process: a server on one iroh endpoint and clients on others, every endpoint on
//! loopback with relays disabled. The endpoints are bare: each binds under a key of the test's
//! own, and the server answers the endpoint ids the test names, with no cluster, no seed and no
//! other crate of the workspace. The server runs as the test's own user, so every command and
//! shpool request runs without the platform's user switch; the virtual-machine test covers the
//! switch as root.
//! The user's shpool daemon runs from the test, on a socket of its own, in the test's environment.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use exec::server::Server;
use exec::{Client, Error, Status};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey};
use pty_process::{Pts, Pty};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

/// How long a test waits for the remote terminal to show what it expects.
const WAIT: Duration = Duration::from_secs(20);

/// Binds an endpoint under `seed`'s key on loopback alone, with relays disabled, finding others
/// through `lookup`.
async fn endpoint(seed: u8, lookup: &MemoryLookup) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&[seed; 32]))
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("a loopback address")
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("an endpoint")
}

/// A server on loopback: its router, its endpoint id, the endpoints it answers, the address
/// lookup its clients use, and the user and sockets it serves.
struct Host {
    router: Router,
    id: EndpointId,
    answered: Arc<Mutex<BTreeSet<EndpointId>>>,
    lookup: MemoryLookup,
    user: String,
    sockets: std::path::PathBuf,
}

impl Host {
    /// Serves exec for `user` to the endpoint of seed 2, with each user's shpool socket under
    /// `sockets`.
    async fn serve(user: &str, sockets: &Path) -> Host {
        let lookup = MemoryLookup::new();
        let client = SecretKey::from_bytes(&[2; 32]).public();
        let answered = Arc::new(Mutex::new(BTreeSet::from([client])));
        let router = Host::router(&lookup, &answered, user, sockets).await;
        Host {
            id: router.endpoint().id(),
            router,
            answered,
            lookup,
            user: user.to_owned(),
            sockets: sockets.to_owned(),
        }
    }

    /// Binds the host's endpoint, which `lookup` finds, and serves exec there for `user` to the
    /// endpoints `answered` holds.
    async fn router(
        lookup: &MemoryLookup,
        answered: &Arc<Mutex<BTreeSet<EndpointId>>>,
        user: &str,
        sockets: &Path,
    ) -> Router {
        let endpoint = endpoint(1, lookup).await;
        lookup.add_endpoint_info(endpoint.addr());
        let answers = {
            let answered = Arc::clone(answered);
            move |endpoint: &EndpointId| answered.lock().expect("unpoisoned").contains(endpoint)
        };
        let server = Server::new(answers, BTreeSet::from([user.to_owned()]), sockets);
        Router::builder(endpoint).accept(exec::ALPN, server).spawn()
    }

    /// Stops the host's process and starts it again under the same key, on a new address, as a
    /// switch restarts it.
    async fn restart(&mut self) {
        self.router.shutdown().await.expect("the router stops");
        self.router = Host::router(&self.lookup, &self.answered, &self.user, &self.sockets).await;
    }

    /// Returns a client of the host on a new endpoint under `seed`'s key.
    async fn client(&self, seed: u8) -> Client {
        Client::new(endpoint(seed, &self.lookup).await, self.id)
    }
}

/// Returns the test's own user, the one the server serves: its effective user's name.
fn own_user() -> String {
    uzers::get_current_username()
        .expect("the test's user has a passwd entry")
        .to_string_lossy()
        .into_owned()
}

// A command's status returns once the command exits while its input stays open, as a pipe the
// caller never closes holds it, and the runtime then shuts down: the read of the input never
// holds the process.
#[test]
#[ignore = "needs the user's login shell"]
fn a_command_returns_while_its_input_stays_open() {
    let (input, held) = io::pipe().expect("a pipe");
    let ran = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let status = runtime.block_on(async {
            let user = own_user();
            let sockets = tempfile::tempdir().expect("a directory");
            let host = Host::serve(&user, sockets.path()).await;
            let client = host.client(2).await;
            let argv = vec!["true".to_owned()];
            let status = client
                .run(&user, argv, input, tokio::io::sink(), tokio::io::sink())
                .await;
            host.router.shutdown().await.expect("the router stops");
            status
        });
        drop(runtime);
        status
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !ran.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "expected the command's status and the runtime's shutdown within 60 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = ran.join().expect("the client's thread").expect("a status");
    assert_eq!(status, Status::Code(0));
    drop(held);
}

/// The output of a command run to its end.
struct Ran {
    status: Status,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs `argv` as `user` with `stdin`, collecting its output.
async fn run(client: &Client, user: &str, argv: &[&str], stdin: &[u8]) -> exec::Result<Ran> {
    let argv = argv.iter().map(|&argument| argument.to_owned()).collect();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = client
        .run(
            user,
            argv,
            io::Cursor::new(stdin.to_vec()),
            &mut stdout,
            &mut stderr,
        )
        .await?;
    Ok(Ran {
        status,
        stdout,
        stderr,
    })
}

// A command's stdout and stderr arrive apart, its stdin is piped, its exit status returns, its
// arguments arrive unparsed and a large output arrives whole; an undeclared user is refused; an
// endpoint exec does not answer is refused until its function answers it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the user's login shell"]
async fn commands_run_as_the_user() {
    let user = own_user();
    let sockets = tempfile::tempdir().expect("a directory");
    let host = Host::serve(&user, sockets.path()).await;
    let client = host.client(2).await;

    let ran = run(
        &client,
        &user,
        &["sh", "-c", "echo out; echo err >&2; exit 3"],
        b"",
    )
    .await
    .expect("a command");
    assert_eq!(ran.status, Status::Code(3));
    assert_eq!(
        (&ran.stdout[..], &ran.stderr[..]),
        (&b"out\n"[..], &b"err\n"[..])
    );

    let ran = run(
        &client,
        &user,
        &["sh", "-c", r#"test "$PWD" = "$HOME""#],
        b"",
    )
    .await
    .expect("a command");
    assert_eq!(
        ran.status,
        Status::Code(0),
        "a command runs in the user's home"
    );

    let ran = run(&client, &user, &["tr", "a-z", "A-Z"], b"piped\ninput")
        .await
        .expect("a command");
    assert_eq!(
        (ran.status, &ran.stdout[..]),
        (Status::Code(0), &b"PIPED\nINPUT"[..])
    );

    let argument = r#"$HOME; * 'single' "double"  two  spaces \ $(id)"#;
    let ran = run(&client, &user, &["printf", "%s|%s", argument, "a b"], b"")
        .await
        .expect("a command");
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        format!("{argument}|a b")
    );

    let ran = run(
        &client,
        &user,
        &["head", "-c", "10000000", "/dev/zero"],
        b"",
    )
    .await
    .expect("a command");
    assert_eq!(ran.stdout.len(), 10_000_000);
    assert!(ran.stdout.iter().all(|&byte| byte == 0));

    let ran = run(&client, &user, &["sh", "-c", "kill -TERM $$"], b"")
        .await
        .expect("a command");
    assert_eq!(ran.status, Status::Signal(15));

    let undeclared = run(&client, "undeclared", &["true"], b"")
        .await
        .err()
        .expect("an undeclared user refused");
    assert!(
        matches!(&undeclared, Error::Refused { reason } if reason.contains("declare `undeclared`")),
        "{undeclared}"
    );

    let stranger = host.client(3).await;
    let refused = run(&stranger, &user, &["true"], b"")
        .await
        .err()
        .expect("a stranger refused");
    let chain = chain(&refused);
    let id = SecretKey::from_bytes(&[3; 32]).public();
    assert!(
        chain.contains(&format!("expected an endpoint exec answers, found {id}")),
        "{chain}"
    );
    // Whom exec answers is its caller's function, so the refusal names no cluster.
    assert!(
        !chain.contains("cluster") && !chain.contains("belmont"),
        "{chain}"
    );
    host.answered.lock().expect("unpoisoned").insert(id);
    let ran = run(&stranger, &user, &["echo", "admitted"], b"")
        .await
        .expect("an admitted endpoint");
    assert_eq!(ran.stdout, b"admitted\n");
}

/// Returns `error` and its sources, joined.
fn chain(error: &dyn std::error::Error) -> String {
    let mut chain = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        chain.push_str(": ");
        chain.push_str(&error.to_string());
        source = error.source();
    }
    chain
}

/// The test's terminal: the master a person types into, and the client's session on its other
/// end.
struct Terminal {
    master: Pty,
    pts: Pts,
    session: JoinHandle<exec::Result<Status>>,
    seen: String,
}

impl Terminal {
    /// Opens `user`'s session on `client` in a new terminal of 24 rows by 80 columns.
    fn open(client: Client, user: &str) -> Terminal {
        let (master, pts) = pty_process::open().expect("a pseudo-terminal");
        master
            .resize(pty_process::Size::new(24, 80))
            .expect("a window size");
        let terminal = rustix::io::dup(&pts).expect("the terminal");
        let user = user.to_owned();
        let session = tokio::spawn(async move { client.session(&user, terminal).await });
        Terminal {
            master,
            pts,
            session,
            seen: String::new(),
        }
    }

    /// Types `line` and a return.
    async fn type_line(&mut self, line: &str) {
        self.master
            .write_all(format!("{line}\r").as_bytes())
            .await
            .expect("typing");
    }

    /// Reads the terminal until its output since the last match holds `needle`.
    async fn expect(&mut self, needle: &str) {
        let read = async {
            let mut buffer = [0; 4096];
            while !self.seen.contains(needle) {
                let read = self.master.read(&mut buffer).await.expect("the terminal");
                assert!(read > 0, "the terminal closed");
                self.seen
                    .push_str(&String::from_utf8_lossy(&buffer[..read]));
            }
        };
        timeout(WAIT, read)
            .await
            .unwrap_or_else(|_| panic!("expected `{needle}`, found {:?}", self.seen));
        let end = self.seen.find(needle).expect("the needle") + needle.len();
        self.seen.drain(..end);
    }

    /// Kills the client: its session's task ends without a word to the host beyond the
    /// connection closing.
    async fn kill(self) {
        self.session.abort();
        self.session.await.ok();
    }
}

/// Waits until `user`'s sessions on `client` are `expected`, by name.
async fn sessions(client: &Client, user: &str, expected: &[(&str, bool)]) {
    let expected: BTreeSet<_> = expected
        .iter()
        .map(|&(name, attached)| (name.to_owned(), attached))
        .collect();
    let mut found = BTreeSet::new();
    for _ in 0..200 {
        found = client
            .list(user)
            .await
            .expect("the sessions")
            .into_iter()
            .map(|session| (session.name, session.attached))
            .collect();
        if found == expected {
            return;
        }
        sleep(Duration::from_millis(50)).await;
    }
    panic!("expected the sessions {expected:?}, found {found:?}");
}

/// The user's shpool daemon on `<sockets>/<user>/shpool.socket`, killed on drop, in the test's
/// environment, with a shell that reads no rc files and starts with the test's PATH.
async fn shpool(user: &str, sockets: &Path) -> tokio::process::Child {
    let bash = which::which("bash").expect("bash on PATH");
    let config = sockets.join("config.toml");
    std::fs::write(
        &config,
        format!(
            "prompt_prefix = \"\"\nkeybinding = []\nnodaemonize = true\nshell = \"{}\"\nnorc = \
             true\ninitial_path = \"{}\"\n[env]\nHISTFILE = \"/dev/null\"\nPS1 = \"$ \"\n",
            bash.display(),
            std::env::var("PATH").expect("PATH"),
        ),
    )
    .expect("the configuration");
    let directory = sockets.join(user);
    std::fs::create_dir(&directory).expect("the socket's directory");
    let socket = directory.join("shpool.socket");
    #[expect(
        clippy::disallowed_methods,
        reason = "the test runs the user's shpool daemon"
    )]
    let daemon = tokio::process::Command::new("shpool")
        .arg("--socket")
        .arg(&socket)
        .arg("--config-file")
        .arg(&config)
        .arg("daemon")
        .kill_on_drop(true)
        .spawn()
        .expect("shpool's daemon");
    for _ in 0..200 {
        if socket.exists() {
            return daemon;
        }
        sleep(Duration::from_millis(25)).await;
    }
    panic!("expected shpool's socket at {}", socket.display());
}

// Without its daemon, a user's sessions are refused with the unit to start. With it: a shell
// answers; a killed client leaves its session detached; a second client lands in it with its
// state; a third, while the second is attached, gets a new session; the listing shows both with
// their states; the session's XDG_RUNTIME_DIR is the test's own, not shpool's directory; a
// resize reaches the remote terminal; the shell's exit is the client's status,
// and the terminal leaves raw mode.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the user's login shell and home directory"]
async fn sessions_outlive_their_clients() {
    let user = own_user();
    let sockets = tempfile::tempdir().expect("a directory");
    let host = Host::serve(&user, sockets.path()).await;
    let lister = host.client(2).await;

    let refused = lister.list(&user).await.expect_err("no daemon");
    #[cfg(target_os = "linux")]
    let start = format!("systemctl start shpool@{user}.socket");
    #[cfg(target_os = "macos")]
    let start = format!("launchctl kickstart system/org.nixos.shpool-{user}");
    assert!(
        matches!(&refused, Error::Refused { reason } if reason.contains(&start)),
        "{refused}"
    );
    let _daemon = shpool(&user, sockets.path()).await;
    sessions(&lister, &user, &[]).await;

    let mut first = Terminal::open(host.client(2).await, &user);
    first
        .type_line("MARK=alpha; echo session-$SHPOOL_SESSION_NAME $((6 * 7))")
        .await;
    first.expect("session-1 42").await;
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    first.type_line("echo runtime-[$XDG_RUNTIME_DIR]").await;
    first.expect(&format!("runtime-[{runtime}]")).await;
    sessions(&lister, &user, &[("1", true)]).await;
    first.kill().await;
    sessions(&lister, &user, &[("1", false)]).await;

    let mut second = Terminal::open(host.client(2).await, &user);
    second
        .type_line("echo session-$SHPOOL_SESSION_NAME mark-$MARK")
        .await;
    second.expect("session-1 mark-alpha").await;

    let mut third = Terminal::open(host.client(2).await, &user);
    third
        .type_line("echo session-$SHPOOL_SESSION_NAME mark-$MARK.")
        .await;
    third.expect("session-2 mark-.").await;
    sessions(&lister, &user, &[("1", true), ("2", true)]).await;
    third.kill().await;
    sessions(&lister, &user, &[("1", true), ("2", false)]).await;

    second
        .master
        .resize(pty_process::Size::new(40, 120))
        .expect("a window size");
    rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::WINCH)
        .expect("a window change");
    let resized = async {
        loop {
            second.type_line("echo size-$(stty size | tr ' ' x)").await;
            match timeout(Duration::from_secs(1), second.expect("size-40x120")).await {
                Ok(()) => return,
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
    };
    timeout(WAIT, resized)
        .await
        .expect("the remote terminal resized");

    let cooked = rustix::termios::tcgetattr(&second.pts).expect("the terminal's mode");
    assert!(
        !cooked
            .local_modes
            .contains(rustix::termios::LocalModes::ICANON),
        "the client's terminal is in raw mode"
    );
    second.type_line("exit 7").await;
    let status = timeout(WAIT, second.session)
        .await
        .expect("the session ends")
        .expect("the client's task")
        .expect("the session");
    assert_eq!(status, Status::Code(7));
    let restored = rustix::termios::tcgetattr(&second.pts).expect("the terminal's mode");
    assert!(
        restored
            .local_modes
            .contains(rustix::termios::LocalModes::ICANON),
        "the client's terminal leaves raw mode"
    );
    sessions(&lister, &user, &[("2", false)]).await;
}

// A session's host restarts: the client says so in one line, attaches the same session again by
// itself, and the shell keeps its state; its exit is the client's status.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the user's login shell and home directory"]
async fn a_session_is_attached_again_when_its_host_restarts() {
    let user = own_user();
    let sockets = tempfile::tempdir().expect("a directory");
    let mut host = Host::serve(&user, sockets.path()).await;
    let _daemon = shpool(&user, sockets.path()).await;
    let lister = host.client(2).await;

    let mut terminal = Terminal::open(host.client(2).await, &user);
    terminal.type_line("MARK=kept; echo ready-$((2 + 3))").await;
    terminal.expect("ready-5").await;
    host.restart().await;
    terminal
        .expect("the connection to the host ended; attaching session `1` again")
        .await;
    terminal.type_line("echo again-$MARK").await;
    terminal.expect("again-kept").await;
    sessions(&lister, &user, &[("1", true)]).await;
    terminal.type_line("exit 3").await;
    let status = timeout(WAIT, terminal.session)
        .await
        .expect("the session ends")
        .expect("the client's task")
        .expect("the session");
    assert_eq!(status, Status::Code(3));
}
