//! What the tests share: the components they serve, built from the workspace under `apps/` for
//! `wasm32-wasip3` with cargo, once per test process, into `apps/` beside the test binary's target
//! directory; and an HTTP/1.0 request.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

/// Returns the directory holding `<package>.wasm` for each package of `apps/`: `status`, and the
/// fixtures `topics`, `filesystem` and `spin`.
pub(crate) fn components() -> &'static PathBuf {
    static COMPONENTS: OnceLock<PathBuf> = OnceLock::new();
    COMPONENTS.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        // The test binary is `<target>/<profile>/deps/<name>`.
        let executable = std::env::current_exe().expect("the test binary's path");
        let target = executable
            .ancestors()
            .nth(3)
            .expect("the target directory")
            .join("apps");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let status = Command::new(cargo)
            .args([
                "build",
                "--release",
                "--locked",
                "--target",
                "wasm32-wasip3",
            ])
            .arg("--manifest-path")
            .arg(root.join("apps/Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .status()
            .expect("cargo runs");
        assert!(status.success(), "building the components of apps/");
        target.join("wasm32-wasip3/release")
    })
}

/// Returns the status and body of `GET <path>` with the host name `host`, sent to `address`.
pub(crate) async fn get(address: SocketAddr, host: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).await.expect("a connection");
    let request = format!("GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("a request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("a response");
    let (head, body) = response.split_once("\r\n\r\n").expect("a head and a body");
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .expect("a status");
    (status, body.to_owned())
}
