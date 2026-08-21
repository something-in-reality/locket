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
    _data: tempfile::TempDir,
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Broker {
    /// Spawns a broker under [`Broker::account`] and blocks until it
    /// answers.
    ///
    /// `IGGY_SERVER` names the binary, the broker's own name, since the
    /// environment is the vendor's. The CI checks and the dev shell both put
    /// it there.
    ///
    /// # Panics
    ///
    /// Panics unless `IGGY_SERVER` names a broker binary that binds its port
    /// within [`BIND_TIMEOUT`].
    #[must_use]
    pub fn start() -> Self {
        let account = Self::account();
        let machine = protocol::Machine::declared();
        let server =
            std::env::var("IGGY_SERVER").expect("IGGY_SERVER: path to the iggy-server binary");
        let data = tempfile::tempdir().unwrap();
        let addr = format!("127.0.0.1:{}", free_port());
        // WebSocket off: it collides on a fixed port and its critical-task failure aborts
        // metadata init.
        let child = Command::new(server)
            .env("IGGY_SYSTEM_PATH", data.path().join(".iggy"))
            .env("IGGY_TCP_ADDRESS", &addr)
            .env("IGGY_TCP_ENABLED", "true")
            .env("IGGY_HTTP_ENABLED", "false")
            .env("IGGY_QUIC_ENABLED", "false")
            .env("IGGY_WEBSOCKET_ENABLED", "false")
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
        Broker {
            child,
            addr: addr.parse().unwrap(),
            _data: data,
        }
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

/// Returns a port the operating system has just confirmed is free.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
