//! An ephemeral postgres for one replay run: initdb into a tempdir, listen on a unix socket
//! only, trust auth — durable nowhere, reachable by nothing else. The final table dump is the
//! transcript's proof of what the app materialized.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const READY_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Ephemeral {
    child: Child,
    pub socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Ephemeral {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Ephemeral {
    /// `initdb` + `postgres` from PATH (the check environment provides them).
    pub async fn start() -> Result<Self> {
        let dir = tempfile::tempdir().context("tempdir for ephemeral postgres")?;
        let data = dir.path().join("data");
        let socket = dir.path().to_path_buf();

        let init = Command::new("initdb")
            .args(["-D"])
            .arg(&data)
            .args([
                "-U",
                "postgres",
                "-A",
                "trust",
                "--no-sync",
                "--locale=C",
                "--encoding=UTF8",
            ])
            .stdout(Stdio::null())
            .output()
            .context("running initdb (is postgres on PATH?)")?;
        if !init.status.success() {
            bail!("initdb failed: {}", String::from_utf8_lossy(&init.stderr));
        }

        let child = Command::new("postgres")
            .args(["-D"])
            .arg(&data)
            .args(["-k"])
            .arg(&socket)
            .args(["-c", "listen_addresses=", "-c", "fsync=off"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("spawning postgres")?;
        let server = Ephemeral {
            child,
            socket,
            _dir: dir,
        };

        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            match server.client("postgres").await {
                Ok(_) => return Ok(server),
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(e) => return Err(e).context("ephemeral postgres never answered"),
            }
        }
    }

    pub async fn client(&self, database: &str) -> Result<tokio_postgres::Client> {
        let (client, connection) = tokio_postgres::Config::new()
            .host(self.socket.display().to_string())
            .user("postgres")
            .dbname(database)
            .connect(tokio_postgres::NoTls)
            .await?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(client)
    }

    /// A fresh database per scenario, with the app's schema applied — replay never sees a
    /// neighbour scenario's rows.
    pub async fn recreate(&self, database: &str, schema: &str) -> Result<()> {
        // One statement per batch: CREATE DATABASE refuses the implicit transaction a
        // multi-statement simple query gets.
        let admin = self.client("postgres").await?;
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS \"{database}\""))
            .await
            .context("dropping the scenario database")?;
        admin
            .batch_execute(&format!("CREATE DATABASE \"{database}\""))
            .await
            .context("creating the scenario database")?;
        self.client(database)
            .await?
            .batch_execute(schema)
            .await
            .context("applying interface/schema/schema.sql")?;
        Ok(())
    }

    /// Every public table's rows, rendered and sorted — the state the scenario left behind.
    pub async fn dump(&self, database: &str) -> Result<String> {
        let client = self.client(database).await?;
        let tables = client
            .query(
                "SELECT table_name FROM information_schema.tables
                 WHERE table_schema = 'public' ORDER BY table_name",
                &[],
            )
            .await?;
        let mut out = String::from("== tables\n");
        for table in tables {
            let name: &str = table.get(0);
            out.push_str(&format!("= {name}\n"));
            let mut lines = client
                .query(&format!("SELECT * FROM \"{name}\""), &[])
                .await?
                .iter()
                .map(crate::host::database::render_row)
                .collect::<Result<Vec<_>>>()?;
            lines.sort();
            for line in lines {
                out.push_str(&line);
                out.push('\n');
            }
        }
        Ok(out)
    }
}
