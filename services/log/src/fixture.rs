//! A scratch broker for tests: one log node on a private port over a temporary
//! data directory, torn down on drop. Never the cluster's [`crate::LOCAL`].

use std::net::{SocketAddr, TcpListener};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// How long the broker gets to bind its port before the test gives up.
const BIND_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Broker {
    child: Child,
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
    /// Spawn a broker on its stock root credential and block until it
    /// answers.
    pub fn start() -> Self {
        Self::start_as(Self::CREDENTIAL)
    }

    /// Spawn a broker whose root account carries `credential` — a cluster's
    /// broker as `belmont-log-credential` provisions it, so a test can stand
    /// the derived family against a real one. `IGGY_SERVER` names the binary
    /// — the broker's own name, since the environment is the vendor's;
    /// the CI checks and the dev shell both put it there.
    pub fn start_as(credential: &str) -> Self {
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
            .env("IGGY_ROOT_USERNAME", crate::ROOT_USER)
            .env("IGGY_ROOT_PASSWORD", credential)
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

    /// The stock root credential a broker nobody provisioned answers to.
    pub const CREDENTIAL: &'static str = "iggy";
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
