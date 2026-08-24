//! A scratch broker for tests: one log node on a private port over a temporary
//! data directory, torn down on drop. Never the cluster's [`crate::LOCAL`].

use std::net::{SocketAddr, TcpListener};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// How long the broker gets to bind its port before the test gives up.
const BIND_TIMEOUT: Duration = Duration::from_secs(30);

/// A running scratch broker, torn down on drop.
#[derive(Debug)]
pub struct Broker {
    child: Child,
    /// The loopback address the broker bound.
    pub addr: SocketAddr,
    data: tempfile::TempDir,
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Broker {
    /// Spawns a broker under [`Broker::account`] and blocks until it
    /// answers.
    ///
    /// # Panics
    ///
    /// Panics unless `IGGY_SERVER` names a broker binary that binds its port
    /// within [`BIND_TIMEOUT`].
    #[must_use]
    pub fn start() -> Self {
        let data = tempfile::tempdir().unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
        Broker {
            child: spawn(&data, addr),
            addr,
            data,
        }
    }

    /// Kills the broker and starts it again over the data directory it left.
    ///
    /// A crash and a restart: the records the broker wrote down are the
    /// records it comes back holding.
    ///
    /// # Panics
    ///
    /// Panics unless the broker binds its port again within [`BIND_TIMEOUT`].
    pub fn restart(&mut self) {
        self.stop();
        self.child = spawn(&self.data, self.addr);
    }

    /// Kills the broker and starts it again over an empty data directory.
    ///
    /// The operator's log wipe, and what a fresh broker on an old address is
    /// to every reader that was on the last one: the offsets restart at zero.
    ///
    /// # Panics
    ///
    /// Panics unless the broker binds its port again within [`BIND_TIMEOUT`].
    pub fn wipe(&mut self) {
        self.stop();
        self.data = tempfile::tempdir().unwrap();
        self.child = spawn(&self.data, self.addr);
    }

    /// Kills the broker and reaps it.
    ///
    /// SIGKILL: the ungraceful stop, so what the broker comes back holding is
    /// what it had written down.
    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Returns the account this broker runs under: what a log host's unit
    /// generates at start, fixed here so a test can present it.
    #[must_use]
    pub fn account() -> crate::Account {
        crate::Account::new("iggy", "fixture")
    }

    /// Returns the loopback transport for this broker, as a program on its
    /// host has it.
    #[must_use]
    pub fn at(&self) -> crate::At {
        crate::At::Local(self.addr.to_string(), Self::account())
    }
}

/// Starts a broker on `addr` over `data`, and blocks until it answers.
///
/// `IGGY_SERVER` names the binary, the broker's own name, since the
/// environment is the vendor's. The CI checks and the dev shell both put it
/// there.
///
/// The durability configuration is the cluster's, from
/// `services/log/nix/default.nix`: an acknowledged append is on disk, so a
/// test measures the broker belmont runs rather than a faster one.
///
/// # Panics
///
/// Panics unless `IGGY_SERVER` names a broker binary that binds `addr` within
/// [`BIND_TIMEOUT`].
fn spawn(data: &tempfile::TempDir, addr: SocketAddr) -> Child {
    let account = Broker::account();
    let machine = protocol::Machine::declared();
    let server = std::env::var("IGGY_SERVER").expect("IGGY_SERVER: path to the iggy-server binary");
    let addr = addr.to_string();
    // WebSocket off: it collides on a fixed port and its critical-task failure aborts
    // metadata init.
    let child = Command::new(server)
        .env("IGGY_SYSTEM_PATH", data.path().join(".iggy"))
        .env("IGGY_TCP_ADDRESS", &addr)
        .env("IGGY_TCP_ENABLED", "true")
        .env("IGGY_HTTP_ENABLED", "false")
        .env("IGGY_QUIC_ENABLED", "false")
        .env("IGGY_WEBSOCKET_ENABLED", "false")
        .env("IGGY_SYSTEM_PARTITION_ENFORCE_FSYNC", "true")
        .env("IGGY_SYSTEM_PARTITION_MESSAGES_REQUIRED_TO_SAVE", "1")
        .env(machine.broker_user, &account.user)
        .env(machine.broker_credential, account.credential.as_str())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn iggy-server");
    let deadline = Instant::now() + BIND_TIMEOUT;
    while std::net::TcpStream::connect(&addr).is_err() {
        assert!(Instant::now() < deadline, "broker never bound {addr}");
        std::thread::sleep(Duration::from_millis(200));
    }
    child
}

/// Returns a port the operating system has just confirmed is free.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
