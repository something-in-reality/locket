//! End-to-end proof of the control plane: a control host answers a status
//! request through palm.wasm over a real iroh connection on loopback.
//!
//! The server's roster names the client, so the guest's `probe` import dials
//! back over the path the inbound connection established — the full chain
//! (wire → wasmtime → guest logic → host import → wire) runs in one call.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use iroh::protocol::Router;
use mesh::{EndpointAddr, SecretKey};
use runtime::ControlHost;

/// The control component under test: `$PALM_COMPONENT` when the build
/// system provides it (the flake check does), otherwise built here with
/// cargo for the inner dev loop.
fn component() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("PALM_COMPONENT") {
        return Ok(PathBuf::from(path));
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let status = Command::new(env!("CARGO"))
        .current_dir(&root)
        .args([
            "build",
            "-p",
            "control",
            "--target",
            "wasm32-wasip2",
            "--release",
        ])
        .status()
        .context("building the control component")?;
    if !status.success() {
        bail!("component build exited with {status}");
    }
    Ok(root.join("target/wasm32-wasip2/release/control.wasm"))
}

/// The endpoint's bound sockets, with unspecified addresses pinned to
/// loopback so the test dials something routable.
fn loopback_addrs(endpoint: &mesh::Endpoint) -> Vec<SocketAddr> {
    endpoint
        .bound_sockets()
        .into_iter()
        .map(|sock| {
            let ip = match sock.ip() {
                IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
                ip => ip,
            };
            SocketAddr::new(ip, sock.port())
        })
        .collect()
}

#[tokio::test]
async fn status_answers_through_the_guest() -> Result<()> {
    let component = component()?;

    let client = mesh::endpoint(SecretKey::from_bytes(&[2u8; 32]), None).await?;
    let client_id = client.id().to_string();

    let server = mesh::endpoint(SecretKey::from_bytes(&[1u8; 32]), None).await?;
    let server_id = server.id();

    let roster = mesh::Roster::parse([("operator", client_id.as_str())], None)?;
    let control = ControlHost::new(&component, "test-host".into(), server.clone(), roster)?;
    let _server_router = Router::builder(server.clone())
        .accept(mesh::ALPN, control)
        .spawn();

    // The client accepts the guest's probe with an empty-rostered control
    // host of its own — the mesh is symmetric.
    let client_control = ControlHost::new(
        &component,
        "operator".into(),
        client.clone(),
        mesh::Roster {
            peers: vec![],
            relay: None,
        },
    )?;
    let _client_router = Router::builder(client.clone())
        .accept(mesh::ALPN, client_control)
        .spawn();

    let mut addr = EndpointAddr::new(server_id);
    for sock in loopback_addrs(&server) {
        addr = addr.with_ip_addr(sock);
    }
    let report = mesh::status(&client, addr.clone()).await?;

    assert_eq!(report.host, "test-host");
    assert_eq!(report.peers.len(), 1);
    assert_eq!(report.peers[0].name, "operator");
    assert!(
        report.peers[0].reachable,
        "the guest's probe dials the client back"
    );

    // The fleet folds through the same guest: the server's component reports
    // itself, then dials its one peer (the client) through the status-of
    // import for the peer's own report. Aggregation is guest-side; the host
    // only moves bytes.
    let fleet = mesh::fleet(&client, addr).await?;
    assert_eq!(
        fleet.len(),
        2,
        "the server folds its report and the client's"
    );
    assert!(
        fleet.iter().any(|r| r.host == "test-host"),
        "the folding host's own report"
    );
    assert!(
        fleet.iter().any(|r| r.host == "operator"),
        "the peer's report, fetched through status-of"
    );
    Ok(())
}
