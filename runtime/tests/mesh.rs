//! The connector proof: the postgres wire over one iroh bidi stream end to end — an
//! ephemeral postgres behind a hand-rolled at-home bridge, `Connector::Mesh` dialing from a
//! second in-process endpoint. Ignored by default; needs initdb/postgres on PATH.

use std::path::PathBuf;

use iroh::{Endpoint, RelayMode, endpoint::presets};
use runtime::harness::database::Ephemeral;
use runtime::host::database::{ALPN, Connector};
use runtime::manifest::Role;

/// The at-home adapter, hand-rolled: accept the database ALPN and pipe each bidi stream to
/// postgres's socket.
async fn bridge(endpoint: Endpoint, socket: PathBuf) {
    while let Some(incoming) = endpoint.accept().await {
        let socket = socket.clone();
        tokio::spawn(async move {
            let Ok(connection) = incoming.await else {
                return;
            };
            while let Ok((send, recv)) = connection.accept_bi().await {
                let socket = socket.clone();
                tokio::spawn(async move {
                    if let Ok(mut pg) = tokio::net::UnixStream::connect(&socket).await {
                        let mut stream = tokio::io::join(recv, send);
                        tokio::io::copy_bidirectional(&mut pg, &mut stream)
                            .await
                            .ok();
                    }
                });
            }
        });
    }
}

#[tokio::test]
#[ignore = "needs postgres; initdb/postgres on PATH (nix shell nixpkgs#postgresql)"]
async fn the_connector_rides_one_iroh_stream() {
    let postgres = Ephemeral::start().await.unwrap();
    // The role and database the connector derives from (app, role) — trust
    // auth, so the delivered credential's content never matters here.
    let admin = postgres.client("postgres").await.unwrap();
    admin
        .batch_execute("CREATE ROLE meter_read LOGIN")
        .await
        .unwrap();
    admin
        .batch_execute("CREATE DATABASE meter OWNER meter_read")
        .await
        .unwrap();

    let home = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let to = home.addr();
    tokio::spawn(bridge(home, postgres.socket.join(".s.PGSQL.5432")));

    let secrets = tempfile::tempdir().unwrap();
    std::fs::write(secrets.path().join("meter.read"), "delivered\n").unwrap();

    let member = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    let connector = Connector::Mesh {
        endpoint: member,
        to,
        secrets: secrets.path().to_path_buf(),
        app: "meter".into(),
    };

    let client = connector.connect(Role::Read).await.unwrap();
    let row = client
        .query_one("SELECT current_user::text, current_database()::text", &[])
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "meter_read");
    assert_eq!(row.get::<_, String>(1), "meter");
}
