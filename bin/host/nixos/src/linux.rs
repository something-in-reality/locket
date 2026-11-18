//! The host process, on Linux: its command line, its protocol handlers and tasks, and the hidden
//! subcommand.

mod backoff;
mod blobs;
mod builder;
mod converge;
mod install;
mod journal;
mod secrets;
mod switch;
mod trial;

use std::convert::Infallible;
use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use identity::Credential;
use iroh::Endpoint;
use iroh::protocol::Router;
use log::server::Server;
use log::{Log, Payload, Record};
use nix::Daemon;
use object::Store;
use protocol::admission::{self, Admission};
use protocol::process::Process;
use protocol::{Declaration, Deploys, Relay, Role, Statuses};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::{info, warn};
use tracing_subscriber::prelude::*;

use install::Installer;

/// The host process's unit, `services.belmont`'s.
const UNIT: &str = "belmont.service";

/// The transient unit a switch runs as.
const SWITCH_UNIT: &str = "belmont-switch.service";

/// The link to the system the host runs, which NixOS's activation writes.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The link to the system the host booted.
const BOOTED_SYSTEM: &str = "/run/booted-system";

/// The system profile, which names the boot loader's default.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// The longest the nix daemon takes to accept a connection or answer a query.
const DAEMON: Duration = Duration::from_mins(1);

/// Connects to the nix daemon that holds the host's store.
///
/// # Errors
///
/// The connection failing, and outlasting [`DAEMON`].
async fn daemon() -> Result<Daemon> {
    let connected = tokio::time::timeout(DAEMON, Daemon::connect())
        .await
        .with_context(|| format!("connecting to the nix daemon outlasted {DAEMON:?}"))?;
    Ok(connected?)
}

/// Returns once `fold` holds a record this process appended, which `holds` recognises, so the
/// task's next decision reads it.
///
/// # Errors
///
/// The fold outlasting the log's bound, [`log::ANSWER`], and the fold ending.
async fn folded<S>(fold: &mut watch::Receiver<S>, holds: impl FnMut(&S) -> bool) -> Result<()> {
    tokio::time::timeout(log::ANSWER, fold.wait_for(holds))
        .await
        .context("a fold holding the record this process appended")?
        .context("a fold ended")?;
    Ok(())
}

/// The events that reach the journal under the process's unit, and from it the `diagnostic`
/// topic, unless `RUST_LOG` names others: those at `info` and above, and of QUIC's state machine
/// and iroh's router their errors alone. The first warns of each path it gives up on, which
/// every client that leaves without closing its connection causes, and the second of each
/// connection no protocol took, which any endpoint that reaches the host's port causes. A
/// protocol's handler logs what its own connection did wrong.
const EVENTS: &str = "info,noq_proto=error,iroh::protocol=error";

/// The command line.
#[derive(Debug, Parser)]
#[command(version, about = "Runs a NixOS host's belmont process")]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

/// What the process runs.
#[derive(Debug, Subcommand)]
enum Command {
    /// Serves the host: its protocols on its endpoint, and its tasks.
    Serve {
        /// The process's configuration, as TOML.
        #[arg(long)]
        config: PathBuf,
        /// The link to the directory the host's secrets are opened into, which each secret's
        /// destination links through.
        #[arg(long)]
        secrets: PathBuf,
        /// The directory that holds each user's shpool socket.
        #[arg(long)]
        sessions: PathBuf,
    },
    /// Switches the host to `system`, confirms the new process, and switches back on failure.
    #[command(hide = true)]
    Switch(switch::Switch),
}

#[tokio::main]
pub(crate) async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let filter = env::var("RUST_LOG").unwrap_or_else(|_| EVENTS.to_owned());
    let filter = tracing_subscriber::EnvFilter::new(filter);
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("connecting to the journal")?)
        .with(filter)
        .init();
    match arguments.command {
        Command::Serve {
            config,
            secrets,
            sessions,
        } => serve(&config, &secrets, sessions).await,
        Command::Switch(switch) => switch.run().await,
    }
}

/// Runs the host until systemd stops the process or a task fails or panics, then shuts the router
/// down, which closes the blob store.
///
/// The process binds the host's endpoint on the relay its credential holds, or n0's, with its
/// [`Admission`] as the hook, serves admission, exec over the shpool sockets below `sessions`,
/// and the log and the blob store when its roles name them, on one router, opens its secrets
/// below the link `secrets`, and tells systemd it is ready. It then folds the `declaration`,
/// `deploy` and `status` topics ([`fold`]), hands the declaration fold to its admission, and runs
/// the journal's forwarder and converge, on a host with a blob store the task that keeps its
/// tags, and on a builder the builder, each a task of one set.
async fn serve(config: &Path, secrets: &Path, sessions: PathBuf) -> Result<()> {
    let process: Process = fs_err::read_to_string(config)?.parse().with_context(|| {
        format!(
            "reading {} as the process's configuration",
            config.display()
        )
    })?;
    let credentials = env::var_os("CREDENTIALS_DIRECTORY").context(
        "expected $CREDENTIALS_DIRECTORY, which systemd sets for a unit that loads the `belmont` \
         credential, found none",
    )?;
    let credential = Credential::read(Path::new(&credentials).join(Credential::NAME))
        .context("reading the host's credential")?;
    let state = PathBuf::from(
        env::var_os("STATE_DIRECTORY")
            .context("expected $STATE_DIRECTORY, which systemd sets for the unit, found none")?,
    );
    let host = credential.seed().id();
    let admission = Admission::new(credential.cluster());

    let endpoint = Endpoint::builder(Relay::from(credential.relay().cloned()))
        .secret_key(credential.seed().endpoint_key())
        .hooks(admission.clone())
        .bind()
        .await
        .context("binding the host's endpoint")?;
    let mut router = Router::builder(endpoint.clone()).accept(admission::ALPN, admission.clone());

    let server = if process.roles.contains(&Role::Log) {
        let writes = admission.clone();
        let server = Server::open(state.join("log"), move |author, topic| {
            writes.writes(author, topic)
        })?;
        router = router.accept(log::ALPN, server.clone());
        Some(server)
    } else {
        None
    };
    let log = server.as_ref().map_or_else(
        || Log::new(endpoint.clone(), credential.log()),
        |server| server.client(&endpoint),
    );

    let store = if process.roles.contains(&Role::Object) || process.roles.contains(&Role::Builder) {
        let store = Store::open(state.join("blobs"), &endpoint).await?;
        router = router.accept(object::ALPN, store.clone());
        Some(store)
    } else {
        None
    };

    let signed = admission.clone();
    let users = process.users.iter().map(|user| user.as_str().to_owned());
    router = router.accept(
        exec::ALPN,
        exec::server::Server::new(
            move |endpoint| signed.is_signed(endpoint),
            users.collect(),
            sessions,
        ),
    );

    let router = router.spawn();
    info!(id = %endpoint.id(), roles = ?process.roles, "serving");
    let mut terminate = signal(SignalKind::terminate()).context("handling SIGTERM")?;
    let tasks = async {
        secrets::open(&process.files, credential.seed(), secrets)?;
        let hangups = signal(SignalKind::hangup()).context("handling SIGHUP")?;
        sd_notify::notify(&[sd_notify::NotifyState::Ready]).context("notifying systemd")?;

        let declarations = fold(&log, Declaration::newest).await?;
        admission.set_declarations(declarations.clone());
        let deploys = fold(&log, Deploys::insert).await?;
        let statuses = fold(&log, Statuses::insert).await?;
        let installer = Installer::new(endpoint.clone(), store.clone());

        let mut tasks: JoinSet<Result<Infallible>> = JoinSet::new();
        let units = [UNIT, SWITCH_UNIT].map(|unit| format!("--unit={unit}"));
        let (journal, forwarded) = journal::Journal::new(units, state.join("journal-cursor"), &log);
        tasks.spawn(journal.run(declarations.clone()));
        if let Some(server) = server {
            tasks.spawn(async move {
                server.closed().await;
                bail!("the log's store stopped writing after a failed commit")
            });
        }
        let paths = converge::Paths::default();
        let converge =
            converge::Converge::new(host, &log, installer.clone(), state.clone(), paths)?;
        tasks.spawn(converge.run(
            declarations.clone(),
            deploys.clone(),
            statuses.clone(),
            hangups,
        ));
        if let Some(store) = &store {
            let tags = blobs::Tags {
                store: store.clone(),
                host,
            };
            tasks.spawn(tags.run(declarations.clone(), deploys.clone()));
        }
        if let Some(store) = &store
            && process.roles.contains(&Role::Builder)
        {
            let builder = builder::Builder::new(host, &state, store.clone(), &log, forwarded)?;
            tasks.spawn(builder.run(installer.clone(), declarations.clone(), deploys.clone()));
        }
        match tasks.join_next().await.context("the process's tasks")? {
            Ok(ended) => ended,
            Err(panicked) => Err(panicked.into()),
        }
    };
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        ended = tasks => ended.map(|never| match never {}),
    };
    router.shutdown().await.context("stopping the router")?;
    result
}

/// Folds `T`'s topic with `f` as [`Log::fold`] does, and folds again each time the log fails to
/// answer within its bound, which it logs once at `warn`. The process's tasks start once the log
/// answers; until then it serves admission and exec, and admits no other host.
///
/// # Errors
///
/// The log refusing the subscription.
async fn fold<T, S, F>(log: &Log<identity::Host>, f: F) -> Result<watch::Receiver<S>>
where
    T: Payload,
    S: Default + Send + Sync + 'static,
    F: FnMut(&mut S, Record<T>) + Clone + Send + 'static,
{
    let mut logged = false;
    loop {
        match log.fold(f.clone()).await {
            Err(error @ log::Error::TimedOut { .. }) if !logged => {
                warn!(%error, "the log does not answer; folding again until it does");
                logged = true;
            }
            Err(log::Error::TimedOut { .. }) => {}
            folded => return Ok(folded?),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use identity::{EndpointId, Format, SecretKey};
    use iroh::RelayMode;
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use serde::{Deserialize, Serialize};

    use super::*;

    /// A payload of the test's topic.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct Note(String);

    impl Format for Note {
        const NAME: &'static str = "a note";
    }

    impl Payload for Note {
        const TOPIC: &'static str = "note";
        type Author = identity::Host;
    }

    /// Counts the events at `warn`.
    struct Warnings(Arc<AtomicUsize>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// Binds an endpoint under the key of `seed` on loopback alone, finding others through
    /// `lookup`.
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

    // A host whose log is unreachable when its process starts folds again past the log's bound,
    // logs that once, and holds the topic once the log's host serves.
    #[tokio::test]
    async fn fold_outlasts_a_log_that_does_not_answer_and_says_so_once() {
        let warnings = Arc::new(AtomicUsize::new(0));
        let layer = Warnings(Arc::clone(&warnings));
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));

        let lookup = MemoryLookup::new();
        let host = endpoint(1, &lookup).await;
        let log = Log::new(
            endpoint(2, &lookup).await,
            host.id().to_string().parse().expect("an id"),
        );
        let mut folding = std::pin::pin!(fold(&log, Vec::<Record<Note>>::push));
        let waited = tokio::time::timeout(Duration::from_secs(35), &mut folding).await;
        assert!(waited.is_err(), "the fold waits for the log past its bound");
        assert_eq!(warnings.load(Ordering::SeqCst), 1);

        let state = tempfile::tempdir().expect("a directory");
        let server = Server::open(state.path(), |_: &EndpointId, _: &str| true).expect("a log");
        let note = Note("held".into());
        let mut writer = server.client(&host).writer();
        writer.append(&note).await.expect("an append");
        lookup.add_endpoint_info(host.addr());
        let router = Router::builder(host).accept(log::ALPN, server).spawn();
        let folded = tokio::time::timeout(Duration::from_secs(35), folding)
            .await
            .expect("the fold resolves once the log serves")
            .expect("the fold");
        assert_eq!(folded.borrow().len(), 1);
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
        router.shutdown().await.expect("the router stops");
    }
}
