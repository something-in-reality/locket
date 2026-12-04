//! [`serve`]: a host's daemon on any platform; and what its endpoints admit ([`Admitted`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use control::Folds;
use control::admission::{self, Admission, Handshake, Principal};
use identity::{Credential, EndpointId, Host, Id, RelayUrl, SecretKey};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use log::Log;
use log::server::Server;
use net::{Admit, Alpn};
use tokio::sync::{Mutex, watch};
use tracing::{info, warn};

use crate::config::Config;
use crate::converge::{Converge, Installer};
use crate::platform::{BLOBS, LOG, Platform, SSH, Settings};
use crate::progress::Appender;
use crate::seat::Seat;
use crate::supervisor::{Restart, Supervisor, changed, until};
use crate::{relay, secrets, tags};

/// The events the daemon logs unless `RUST_LOG` names others.
pub const EVENTS: &str =
    "info,noq_proto=error,iroh::protocol=error,iroh_util::connection_pool=warn";

/// The protocols a unit reaches on a host's endpoints: the handshake, the log, the blob store and
/// its tags. ssh is an operator's and a host's alone.
const UNITS: [Alpn; 4] = [admission::ALPN, log::ALPN, blob::ALPN, blob::TAG];

/// What a host's endpoints admit, by the newest `Declaration` the admission holds: any peer to the
/// admission handshake, a unit to the protocols units reach ([`UNITS`]), and an operator or a host
/// to every protocol.
#[derive(Debug, Clone)]
pub(crate) struct Admitted(pub(crate) watch::Receiver<Admission>);

impl Admit for Admitted {
    fn admits(&self, peer: &EndpointId, alpn: &Alpn) -> bool {
        match self.0.borrow().principal(peer) {
            None => *alpn == admission::ALPN,
            Some(Principal::Unit(_)) => UNITS.contains(alpn),
            Some(Principal::Operator | Principal::Host(_)) => true,
        }
    }
}

/// How the daemon's endpoints bind: on the credential's relay, admitting as [`Admitted`] does,
/// and under `test-utils` on the settings' network.
#[derive(Debug, Clone)]
pub(crate) struct Binder {
    relay: Option<RelayUrl>,
    admitted: Admitted,
    #[cfg(feature = "test-utils")]
    network: Option<net::Loopback>,
}

impl Binder {
    /// Returns the builder of an endpoint under `key`, on any port.
    pub(crate) fn builder(&self, key: SecretKey) -> net::Builder {
        let builder = net::Builder::new(key, self.relay.clone()).admit(self.admitted.clone());
        #[cfg(feature = "test-utils")]
        let builder = match &self.network {
            Some(network) => builder.loopback(network),
            None => builder,
        };
        builder
    }

    /// Returns the builder of the host's endpoint under `key`, on the hosts' port, [`net::PORT`].
    fn host(&self, key: SecretKey) -> net::Builder {
        #[cfg(feature = "test-utils")]
        if self.network.is_some() {
            return self.builder(key);
        }
        self.builder(key).port(net::PORT)
    }
}

/// Returns the folds of `log`, waiting without bound for the log to answer, and while the log
/// refuses the host, as it refuses a host no `Declaration` names yet, asking again after a wait
/// doubling from `backoff` to a minute.
async fn folded(log: &Log, backoff: Duration) -> Result<Folds> {
    let mut waits = net::Backoff::new(backoff, Duration::from_mins(1));
    loop {
        match Folds::fold(&log.timeout(None)).await {
            Err(error) if error.is_refused() => {
                info!("log refuses host: waiting for a declaration naming it");
                tokio::time::sleep(waits.next()).await;
            }
            folded => return Ok(folded?),
        }
    }
}

/// Returns whether `host` holds a seat in the log: it holds the log's seed (`seeded`), or the
/// newest `Declaration` names it a store host. Without a `Declaration`, `None`.
fn seated(folds: &control::fold::Ref<'_>, host: Id<Host>, seeded: bool) -> Option<bool> {
    let newest = folds.declaration()?;
    Some(seeded || newest.payload.topology().stores(host))
}

/// Runs the host `credential` names on `platform`, as `config` states it, until its service
/// manager stops the daemon ([`Platform::stop`]), a task fails or panics, the host hands the log
/// over, or its seat in the log changes; then ends every task, stops the seat, and shuts the
/// router down, which closes the blob store.
///
/// The daemon binds the host's endpoint on the credential's relay, admitting as [`Admitted`]
/// does, and serves on one router admission's handshake, the blob store and its tags, and ssh,
/// whose sshd logs in `config`'s users. A store host, or one whose
/// configuration carries the log's sealed seed, takes the log's [`Seat`]. Where the platform names
/// a link for them, the daemon opens `config`'s secrets below it. It tells its service manager it
/// is ready, folds the log, waiting for it without bound, and runs its tasks under one
/// [`Supervisor`]: admission kept to the newest `Declaration`, the platform's own, converge, the
/// relay's follower where the platform loads the credential from a file, the blob store's tags,
/// the seat, and the check that the host's seat is the one the newest `Declaration` gives it,
/// which ends the daemon to start again with it, a replica it no longer holds removed.
///
/// # Errors
///
/// The endpoint failing to bind, a store or ssh's files failing to open, a secret failing to
/// open, the log's seed failing to open, and a task failing.
pub async fn serve(
    platform: impl Platform,
    credential: Credential<Host>,
    config: &Config,
    settings: Settings,
) -> Result<()> {
    let platform = Arc::new(platform);
    let state = platform.state().to_owned();
    let host = credential.seed().id();
    let (admission, admitted) = watch::channel(Admission::new(credential.locket()));
    let binder = Binder {
        relay: credential.relay().cloned(),
        admitted: Admitted(admitted.clone()),
        #[cfg(feature = "test-utils")]
        network: settings.network.clone(),
    };
    let endpoint = binder.host(credential.seed().endpoint_key()).bind().await;
    let endpoint = endpoint.context("failed to bind the host endpoint")?;

    let seed = config.log.as_ref().map(|sealed| {
        let opened = credential.seed().open_log(sealed);
        opened.context("failed to open the log's seed")
    });
    let seed = seed.transpose()?;
    let seeded = seed.is_some();
    let seat = if seeded || Server::exists(state.join(LOG)) {
        let machine = match seed {
            Some(_) => platform.machine().await?,
            None => None,
        };
        let held = (seed, machine.as_deref());
        let bound = (binder.clone(), admission.clone());
        let seat = Seat::open(&state, credential.log(), held, &endpoint, bound).await?;
        Some(Arc::new(seat))
    } else {
        None
    };
    let log = seat.as_ref().map_or_else(
        || Log::new(endpoint.clone(), credential.log()),
        |seat| seat.client(&endpoint),
    );
    let (leads, leading) = watch::channel(seat.as_ref().is_some_and(|seat| seat.leads()));

    let store = blob::Store::open(state.join(BLOBS), &endpoint, None).await?;
    let keys = ssh::Keys::from(credential.seed());
    let ssh = ssh::Server::new(state.join(SSH), &keys, &config.users)
        .context("failed to write the sshd files")?;
    let router = endpoint
        .router()
        .accept(admission::ALPN, Handshake::new(admission.clone()))
        .accept(blob::ALPN, store.clone())
        .accept(blob::TAG, blob::Tags::new(store.clone(), admitted.clone()))
        .accept(ssh::ALPN, Ssh(ssh, admitted.clone()));
    let router = router.spawn();
    info!(id = %endpoint.id(), "serving");

    let stop = platform.stop()?;
    let reloads = platform.reloads()?;
    let unseat = Arc::new(AtomicBool::new(false));
    let mut supervisor = None;
    let running = async {
        if let Some(link) = platform.secrets() {
            secrets::open(&config.opened, &credential, link)?;
        }
        platform.ready()?;
        let folds = folded(&log, settings.backoff).await?;
        let progress = Appender::spawn(&log);
        let tasks = supervisor.insert(Supervisor::new(settings.backoff, reloads.clone()));

        let declared = Arc::new(Mutex::new(folds.clone()));
        tasks.spawn("admission", Restart::Always, move || {
            let (folds, admission) = (Arc::clone(&declared), admission.clone());
            async move {
                let mut folds = folds.lock().await;
                if let Some(newest) = folds.borrow().declaration() {
                    admission.send_modify(|admission| admission.declare(&newest.payload));
                }
                Ok(changed(&mut folds).await?)
            }
        });
        platform.spawn(tasks, &log, &folds);
        let converge = Arc::new(Mutex::new(Converge {
            host,
            writer: log.writer(),
            progress,
            log: log.clone(),
            installer: Installer {
                endpoint: endpoint.clone(),
                store: store.clone(),
                socket: settings.nix.clone(),
            },
            platform: Arc::clone(&platform),
            leads: leading,
            reloads: reloads.clone(),
            folds: folds.clone(),
        }));
        tasks.spawn("converge", Restart::Always, move || {
            let converge = Arc::clone(&converge);
            async move { converge.lock().await.run().await }
        });
        if let Some(path) = platform.credential() {
            let held = Credential::<Host>::try_from(credential.to_bytes().as_slice())?;
            let (path, folds) = (path.to_owned(), folds.clone());
            let mut held = Some(held);
            tasks.spawn("relay", Restart::No, move || {
                let held = held.take().expect("a restart-no task runs once");
                let path = path.clone();
                let mut folds = folds.clone();
                async move { relay::follow(&mut folds, &held, &path).await }
            });
        }
        let kept = Arc::new(Mutex::new(folds.clone()));
        let tagged = store.clone();
        tasks.spawn("tags", Restart::Always, move || {
            let (folds, store) = (Arc::clone(&kept), tagged.clone());
            async move {
                let mut folds = folds.lock().await;
                tags::keep(&store, host, &folds).await?;
                Ok(changed(&mut folds).await?)
            }
        });
        if let Some(seat) = &seat {
            let (seat, folds) = (Arc::clone(seat), folds.clone());
            let mut leads = Some(leads);
            tasks.spawn("seat", Restart::No, move || {
                let (seat, leads) = (Arc::clone(&seat), leads.take());
                let mut folds = folds.clone();
                async move {
                    let leads = leads.expect("a restart-no task runs once");
                    seat.run(&mut folds, host, &leads).await
                }
            });
        }
        let has = seat.is_some();
        let (held, unseat, state) = (folds, Arc::clone(&unseat), state.clone());
        tasks.spawn("role", Restart::No, move || {
            let (mut folds, unseat, state) = (held.clone(), Arc::clone(&unseat), state.clone());
            async move {
                let mut wants = has;
                until(&mut folds, None, |folds| {
                    wants = seated(folds, host, seeded).unwrap_or(has);
                    wants != has
                })
                .await?;
                if wants {
                    Server::create_replica(state.join(LOG))?;
                    info!("store host: restarting to replicate the log");
                } else {
                    unseat.store(true, Ordering::SeqCst);
                    info!("no longer a store host: restarting without the log");
                }
                Ok(())
            }
        });
        tasks.run().await
    };
    let result = tokio::select! {
        () = stop => Ok(()),
        ended = running => ended,
    };
    // Every task ends before the seat and the router stop, so none is inside the blob store as
    // the router closes it.
    if let Some(tasks) = &mut supervisor {
        tasks.shutdown().await;
    }
    let mut stopped = Vec::new();
    if let Some(seat) = &seat {
        stopped.push(seat.shutdown().await);
        if unseat.load(Ordering::SeqCst) && seat.replicates() {
            let removed = fs_err::remove_dir_all(state.join(LOG));
            stopped.push(removed.context("failed to remove the log's replica"));
        }
    }
    let router = router.shutdown().await;
    stopped.push(router.context("failed to stop the router"));
    // The first error is the daemon's; each failure to stop after it is logged.
    stopped
        .into_iter()
        .fold(result, |result, stopped| match (result, stopped) {
            (Err(error), Err(stopping)) => {
                warn!(error = %format_args!("{stopping:#}"), "failed to stop");
                Err(error)
            }
            (result, stopped) => result.and(stopped),
        })
}

/// The host's ssh server and the admission it names peers by, logging which principal each
/// connection is from: sshd reads its connection from a pipe, so its own log names no peer.
#[derive(Debug, Clone)]
struct Ssh(ssh::Server, watch::Receiver<Admission>);

impl ProtocolHandler for Ssh {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        match self.1.borrow().principal(&remote) {
            Some(Principal::Host(host)) => info!(%host, "ssh"),
            _ => info!(%remote, "ssh from an operator"),
        }
        self.0.accept(connection).await
    }
}

#[cfg(test)]
mod tests {
    use control::{Declaration, Grant, Roles, Topology, Unit};
    use identity::{Names, Root, Seed};
    use std::collections::BTreeMap;

    use super::*;

    // A host's endpoints admit an operator and a host to every protocol, a unit to the
    // handshake, the log, the blob store and its tags alone, and a stranger to the handshake
    // alone.
    #[test]
    fn units_reach_the_log_and_the_blob_store_alone() {
        let root = Seed::<Root>::generate();
        let names = |host: &str| Names {
            locket: "dev".parse().expect("a name"),
            host: host.parse().expect("a name"),
        };
        let host = Credential::new(&root, names("dev-3"), None);
        let runner = host.unit(&"runner".parse().expect("a name"));
        let unit = Unit {
            host: host.seed().id(),
            name: "runner".parse().expect("a name"),
            id: runner.seed().id(),
            grant: Grant::default(),
        };
        let hosts = BTreeMap::from([("dev-3".parse().expect("a name"), host.seed().id())]);
        let roles = Roles::new(vec!["dev-3".parse().expect("a name")]).expect("the roles");
        let topology = Topology::new(hosts, roles, vec![unit]).expect("a topology");
        let declaration = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
        let mut admission = Admission::new(host.locket());
        admission.declare(&declaration);
        let admitted = Admitted(watch::channel(admission).1);

        let stranger = SecretKey::from_bytes(&[3; 32]).public();
        let (host, unit) = (
            EndpointId::from(host.seed().id()),
            runner.seed().id().into(),
        );
        for alpn in [admission::ALPN, log::ALPN, blob::ALPN, blob::TAG, ssh::ALPN] {
            assert!(admitted.admits(&host, &alpn), "{alpn:?}");
            let reaches = UNITS.contains(&alpn);
            assert_eq!(admitted.admits(&unit, &alpn), reaches, "{alpn:?}");
            let handshake = alpn == admission::ALPN;
            assert_eq!(admitted.admits(&stranger, &alpn), handshake, "{alpn:?}");
        }
    }
}
