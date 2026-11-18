//! [`Builder`]: a builder's passes, each a function of the newest `Declaration` and the `Deploy`
//! fold.
//!
//! A pass installs the declaration, builds the evaluator the declaration pins and runs it for
//! this builder, and for each host it prints, unless `protocol::built`, builds the system rooted
//! at an out-link in the state directory, adds its closure to the blob store, and appends a
//! `Deploy`. A failed build appends a `Deploy` holding the error, and the pass fails, so it runs
//! again after a backoff; a `Deploy` equal to the host's newest is appended once. Any other
//! failure, of the daemon's connection, the blob store or the log, fails the pass and appends
//! nothing.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use build::{Evaluation, Evaluator};
use identity::{Host, Id, Name};
use iroh_blobs::api::TempTag;
use log::{Log, Offset, Writer};
use nix::{Daemon, Platform, System, Tree};
use object::Closure;
use object::server::Store;
use protocol::{Declaration, Deploy, Deploys, Newest};
use tokio::sync::watch;
use tracing::{info, warn};

use super::install::Installer;
use super::pass::Backoff;

/// The longest the evaluator takes to evaluate, build, or run.
const EVALUATE: Duration = Duration::from_mins(30);

/// The longest the deploy fold takes to hold a `Deploy` this builder appended.
const FOLDED: Duration = Duration::from_mins(1);

/// The longest one system takes to build.
const BUILD: Duration = Duration::from_hours(6);

/// A builder: its host and platform, the cluster it builds, its directory, the blob store its
/// closures enter, the log and its writer of `Deploy`, and the temporary tag holding each host's
/// newest closure until the keep set tags it. The writer opens at the first append, since the log
/// authorizes a builder once a `Declaration` names it.
#[derive(Debug)]
pub(crate) struct Builder {
    host: Id<Host>,
    platform: Platform,
    cluster: Name,
    dir: PathBuf,
    store: Store,
    log: Log,
    writer: Option<Writer<Deploy>>,
    appended: Option<(Id<Host>, Offset)>,
    tags: BTreeMap<Id<Host>, TempTag>,
}

impl Builder {
    /// Returns the builder `host` on `platform` of the cluster `cluster`, keeping its out-links
    /// below `state`, adding closures to `store` and appending to `log`.
    ///
    /// # Errors
    ///
    /// Its directory failing to be created.
    pub(crate) fn new(
        host: Id<Host>,
        platform: Platform,
        cluster: Name,
        state: &Path,
        store: Store,
        log: Log,
    ) -> Result<Builder> {
        let dir = state.join("builder");
        fs_err::create_dir_all(dir.join("systems"))?;
        Ok(Builder {
            host,
            platform,
            cluster,
            dir,
            store,
            log,
            writer: None,
            appended: None,
            tags: BTreeMap::new(),
        })
    }

    /// Runs a pass on each change of the newest `Declaration` or the `Deploy` fold, installing the
    /// declaration with `installer`.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        mut self,
        installer: Installer,
        mut declarations: watch::Receiver<Newest<Declaration>>,
        mut deploys: watch::Receiver<Deploys>,
    ) -> Result<Infallible> {
        let mut backoff = Backoff::default();
        loop {
            let passed = self.pass(&installer, &declarations, &deploys).await;
            let changed = async {
                tokio::select! {
                    changed = declarations.changed() => changed,
                    changed = deploys.changed() => changed,
                }
                .context("a fold ended")
            };
            backoff.next("builder", passed, changed).await?;
        }
    }

    /// Waits for the deploy fold to hold this builder's last `Deploy`, installs the newest
    /// declaration, builds the evaluator it pins, and builds each unbuilt system the evaluator
    /// prints for this builder.
    async fn pass(
        &mut self,
        installer: &Installer,
        declarations: &watch::Receiver<Newest<Declaration>>,
        deploys: &watch::Receiver<Deploys>,
    ) -> Result<()> {
        let Some(declaration) = declarations.borrow().get().cloned() else {
            return Ok(());
        };
        let providers = installer.providers(&declarations.borrow(), Some(declaration.author));
        if let Some((host, offset)) = self.appended.take() {
            let mut deploys = deploys.clone();
            let folded = deploys.wait_for(|deploys| {
                deploys
                    .get(host)
                    .is_some_and(|newest| newest.offset >= offset)
            });
            tokio::time::timeout(FOLDED, folded)
                .await
                .context("the deploy fold holding this builder's last `Deploy`")?
                .context("the deploy fold ended")?;
        }
        let deploys = deploys.borrow().clone();
        let Declaration {
            source,
            closure,
            belmont,
            ..
        } = &declaration.payload;
        let mut daemon = Daemon::connect().await?;
        installer
            .install(source, *closure, providers, &mut daemon)
            .await?;
        let evaluator = async {
            Evaluator::derivation(belmont, self.platform)
                .await?
                .build(&mut daemon, &self.dir.join("evaluator"))
                .await
        };
        let evaluator = tokio::time::timeout(EVALUATE, evaluator)
            .await
            .context("building the evaluator outlasted its bound")??;
        let infra = Tree::query(&mut daemon, source).await?;
        self.systems(
            &evaluator,
            &infra,
            declaration.offset,
            &deploys,
            &mut daemon,
        )
        .await
    }

    /// Runs `evaluator` over `infra` for this builder, and for each host it prints whose system
    /// for the declaration at `declaration` is unbuilt, builds it and appends its `Deploy` unless
    /// it equals the host's newest in `deploys`.
    ///
    /// # Errors
    ///
    /// The evaluator failing, a `Deploy` failing to append, and the last build that failed.
    async fn systems(
        &mut self,
        evaluator: &Evaluator,
        infra: &Tree,
        declaration: Offset,
        deploys: &Deploys,
        daemon: &mut Daemon,
    ) -> Result<()> {
        let evaluations = tokio::time::timeout(
            EVALUATE,
            evaluator.evaluate(infra, &self.cluster, self.host),
        )
        .await
        .context("the evaluator outlasted its bound")??;
        let mut failed = None;
        for evaluation in evaluations {
            let host = evaluation.host;
            let out_path = evaluation.derivation.out_path();
            if protocol::built(deploys, host, declaration, out_path) {
                continue;
            }
            let result = match self.build(&evaluation, daemon).await? {
                Ok(system) => {
                    let tag = self.store.add(system.store_path(), daemon).await?;
                    let closure = Closure::from(tag.hash());
                    self.tags.insert(host, tag);
                    Ok((system, closure))
                }
                Err(error) => {
                    warn!(%host, %error, "building");
                    failed = Some(anyhow::anyhow!(error.clone()));
                    Err(error)
                }
            };
            let deploy = Deploy {
                host,
                declaration,
                result,
            };
            if deploys
                .get(host)
                .is_none_or(|newest| newest.payload != deploy)
            {
                let writer = match self.writer.take() {
                    Some(writer) => writer,
                    None => self.log.writer().await?,
                };
                let offset = self.writer.insert(writer).append(&deploy).await?;
                self.appended = Some((host, offset));
                info!(%host, %offset, result = ?deploy.result, "deployed");
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// Builds the system of `evaluation`, rooted at its host's out-link. Returns the build's own
    /// failure inside `Ok`: the daemon refusing the build, or the build outlasting [`BUILD`],
    /// which a `Deploy` records.
    ///
    /// # Errors
    ///
    /// Any other failure, such as the daemon's connection breaking, which fails the pass.
    async fn build(
        &self,
        evaluation: &Evaluation,
        daemon: &mut Daemon,
    ) -> Result<Result<System, String>> {
        let out_link = self.dir.join("systems").join(evaluation.host.to_string());
        let built = evaluation.derivation.build(daemon, &out_link);
        match tokio::time::timeout(BUILD, built).await {
            Ok(Ok(system)) => Ok(Ok(system)),
            Ok(Err(refused @ nix::Error::Refused { .. })) => Ok(Err(refused.to_string())),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Ok(Err(format!(
                "building {} outlasted {BUILD:?}",
                evaluation.derivation.out_path()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use log::Access;
    use log::server::Server;
    use log::{Payload as _, Record};
    use nix::{FileSystemObject, Output as _, StorePath};
    use tokio::process::{Child, Command};

    use super::*;

    /// A store in a temporary directory, the daemon serving it over its standard streams, and its
    /// root.
    struct TestStore {
        daemon: Daemon,
        root: PathBuf,
        _process: Child,
        _dir: tempfile::TempDir,
    }

    impl TestStore {
        async fn new() -> TestStore {
            let dir = tempfile::tempdir().expect("a directory");
            let root = dir.path().canonicalize().expect("the directory's path");
            let mut process = Command::new("nix")
                .args(["--extra-experimental-features", "nix-command"])
                .args(["daemon", "--stdio", "--store"])
                .arg(&root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("nix runs");
            let stream = tokio::io::join(
                process.stdout.take().expect("standard output is piped"),
                process.stdin.take().expect("standard input is piped"),
            );
            TestStore {
                daemon: Daemon::handshake(stream).await.expect("the handshake"),
                root,
                _process: process,
                _dir: dir,
            }
        }

        /// Instantiates a derivation named `name` whose builder runs `script`, and returns its
        /// derivation and output paths.
        async fn derivation(&self, name: &str, script: &str) -> (StorePath, StorePath) {
            let expression = format!(
                r#"derivation {{ name = "{name}"; system = "{}-linux"; builder = "/bin/sh"; args = [ "-c" "{script}" ]; }}"#,
                std::env::consts::ARCH
            );
            let drv_path = output(
                Command::new("nix-instantiate")
                    .arg("--store")
                    .arg(&self.root)
                    .args(["--expr", &expression]),
            )
            .await;
            let out_path = output(
                Command::new("nix-store")
                    .arg("--store")
                    .arg(&self.root)
                    .args(["--query", "--outputs", &drv_path.to_string()]),
            )
            .await;
            (drv_path, out_path)
        }
    }

    /// Runs `command` and returns the store path it prints.
    async fn output(command: &mut Command) -> StorePath {
        let output = command
            .stderr(Stdio::inherit())
            .output()
            .await
            .expect("runs");
        assert!(output.status.success(), "{command:?}: {}", output.status);
        String::from_utf8(output.stdout)
            .expect("utf-8")
            .trim()
            .parse()
            .expect("a store path")
    }

    /// Returns an evaluator in this machine's store whose program prints `lines`.
    async fn evaluator(lines: &[String]) -> Evaluator {
        let dir = tempfile::tempdir().expect("a directory");
        let bin = dir.path().join("evaluator/bin");
        fs_err::create_dir_all(&bin).expect("a directory");
        let program = bin.join("belmont-nixos");
        let script = format!("#!/bin/sh\ncat <<'EOF'\n{}\nEOF\n", lines.join("\n"));
        fs_err::write(&program, script).expect("the program");
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .expect("an executable");
        let store_path = output(
            Command::new("nix-store")
                .arg("--add")
                .arg(dir.path().join("evaluator")),
        )
        .await;
        Evaluator::from_out_path(store_path).expect("an evaluator")
    }

    /// Returns the id of the key of `seed`.
    fn id(seed: u8) -> Id<Host> {
        identity::SecretKey::from_bytes(&[seed; 32])
            .public()
            .to_string()
            .parse()
            .expect("an id")
    }

    // A pass against a fake evaluator appends a successful `Deploy` for a host that builds and a
    // failed one for a host whose build fails, leaves a host built for the declaration alone, and
    // a second pass over the same declaration appends nothing.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs this machine's nix daemon to build"]
    async fn pass_appends_a_deploy_per_changed_result() {
        let mut test = TestStore::new().await;
        let (builder, built, failing, unchanged) = (id(1), id(2), id(3), id(4));
        let declaration = Offset::from(7);
        let succeeds = test
            .derivation("belmont-builder-succeeds", "echo built > $out")
            .await;
        let fails = test.derivation("belmont-builder-fails", "exit 1").await;
        let held = test
            .derivation("belmont-builder-held", "echo held > $out")
            .await;
        let line = |host: Id<Host>, (drv_path, out_path): &(StorePath, StorePath)| {
            Evaluation {
                host,
                derivation: nix::Derivation::new(drv_path.clone(), out_path.clone()),
            }
            .to_string()
        };
        let evaluator = evaluator(&[
            line(built, &succeeds),
            line(failing, &fails),
            line(unchanged, &held),
        ])
        .await;
        let infra = Tree::add(
            &mut test.daemon,
            &FileSystemObject::Regular {
                executable: false,
                contents: b"[cluster]\n".to_vec(),
            },
        )
        .await
        .expect("the declaration's directory");

        // The log authorizes the builder only after the builder is made, as a `Declaration`
        // naming it does on a host's first boot.
        let state = tempfile::tempdir().expect("a directory");
        let server = Server::open(state.path().join("log"), Access::default()).expect("a log");
        let log = server.client(builder.into());
        let store = Store::memory();
        let cluster = "dev".parse().expect("a name");
        let mut pass = Builder::new(
            builder,
            Platform::X86_64Linux,
            cluster,
            state.path(),
            store,
            log.clone(),
        )
        .expect("a builder");
        server.set_access(Access::from_iter([(Deploy::TOPIC, vec![builder.into()])]));
        let mut writer = log.writer::<Deploy>().await.expect("a writer");
        let held_system = System::from(held.1.clone());
        let held_closure = Closure::from(iroh_blobs::Hash::new(b"held"));
        writer
            .append(&Deploy {
                host: unchanged,
                declaration,
                result: Ok((held_system.clone(), held_closure)),
            })
            .await
            .expect("the held deploy");
        let mut records = log
            .fold::<Deploy, Vec<Record<Deploy>>>()
            .await
            .expect("the deploys");
        let mut deploys = log.fold::<Deploy, Deploys>().await.expect("the fold");

        let snapshot = deploys.borrow_and_update().clone();
        let refusal = pass
            .systems(&evaluator, &infra, declaration, &snapshot, &mut test.daemon)
            .await
            .expect_err("a build fails");
        assert!(
            format!("{refusal:#}").contains("belmont-builder-fails"),
            "{refusal:#}"
        );

        records
            .wait_for(|records| records.len() == 3)
            .await
            .expect("three deploys");
        let appended: Vec<Deploy> = records
            .borrow_and_update()
            .iter()
            .skip(1)
            .map(|record| record.payload.clone())
            .collect();
        let [succeeded, failed] = appended.as_slice() else {
            panic!("expected two appended deploys, found {appended:?}");
        };
        assert_eq!(succeeded.host, built);
        assert_eq!(succeeded.declaration, declaration);
        let (system, closure) = succeeded.result.as_ref().expect("a built system");
        assert_eq!(system.store_path(), &succeeds.1);
        assert_eq!(pass.tags[&built].hash(), (*closure).into());
        assert_eq!(failed.host, failing);
        assert!(
            failed
                .result
                .as_ref()
                .is_err_and(|error| error.contains("belmont-builder-fails"))
        );
        let held_built = test.daemon.query_path_info(&held.1).await.expect("a query");
        assert_eq!(held_built, None, "the held system is left unbuilt");

        deploys
            .wait_for(|deploys| deploys.get(failing).is_some())
            .await
            .expect("the fold holds the failure");
        let snapshot = deploys.borrow_and_update().clone();
        pass.systems(&evaluator, &infra, declaration, &snapshot, &mut test.daemon)
            .await
            .expect_err("the build fails again");
        let sentinel = Deploy {
            host: builder,
            declaration,
            result: Err("a sentinel".to_owned()),
        };
        writer.append(&sentinel).await.expect("the sentinel");
        records
            .wait_for(|records| records.len() >= 4)
            .await
            .expect("the sentinel folds");
        let after: Vec<Deploy> = records
            .borrow()
            .iter()
            .skip(3)
            .map(|record| record.payload.clone())
            .collect();
        assert_eq!(after, [sentinel], "an unchanged result appends nothing");
    }
}
