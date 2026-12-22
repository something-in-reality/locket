//! Faults over a simulation: [`Faults`], a schedule drawn from the seed that partitions sites,
//! stops hosts, and delays and drops messages; [`Ledger`], which appends numbered lines while it
//! runs and records each one acknowledged; and the rare states the two reach ([`Reached`]),
//! counted so that a soak can tell its seeds still reach them.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use database::Database;
use identity::EndpointId;
use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::database::{Record, Topic};
use schema::kernel::Diagnostic;
use schema::{Name, OPERATOR, Principal};
use simulation::Hosts;
use tokio_util::task::AbortOnDropHandle;

use crate::workload::Change;

/// The component named by a ledger's lines.
const LEDGER: &str = "ledger";

/// The environment variable that names the file a run appends its counts of [`Reached`] to.
const REACHED: &str = "LOCKET_REACHED";

/// A rare state that a schedule of faults or a ledger reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reached {
    /// The primary stopped while an append of a ledger was in flight.
    PrimaryStoppedMidAppend,
    /// An append of a ledger failed.
    AppendFailed,
    /// A host's switch in place awaited its confirmation, its rollback timer armed, while the
    /// host was partitioned from the primary.
    ConfirmationCutOff,
    /// A follower was promoted while it lacked events that the old primary had stored.
    FollowerBehind,
    /// A workload drew a change of this kind.
    Drawn(Change),
    /// The files of a workload's change produced no declaration, or one that moves the database
    /// to a host that is not a replica of the running declaration, so its deploy was refused
    /// before anything changed, and the change was undone.
    Invalid,
    /// A deploy of a workload's change was refused for another cause, such as a database that
    /// does not answer.
    Refused,
    /// A deploy of a workload's change failed.
    Failed,
    /// A deploy of a workload's change ended unfinished.
    Unfinished,
    /// A deploy of a workload's change ran longer than a person waits, and was interrupted.
    Interrupted,
}

impl Reached {
    /// Returns whether the state is only tallied: a soak does not require that its seeds reach
    /// it, as it does every other state.
    fn tallied(self) -> bool {
        matches!(
            self,
            Reached::Invalid
                | Reached::Refused
                | Reached::Failed
                | Reached::Unfinished
                | Reached::Interrupted
        )
    }
}

/// What a simulation's ledgers and schedules of faults share: the appends in flight, and how
/// often each rare state was reached.
#[derive(Debug, Default)]
pub(crate) struct Counts {
    appending: AtomicUsize,
    reached: Mutex<BTreeMap<Reached, u64>>,
}

impl Counts {
    /// Counts `state` once more.
    pub(crate) fn reach(&self, state: Reached) {
        *self.reached.lock().entry(state).or_default() += 1;
    }

    /// Returns the guard of an append in flight, counted until it is dropped.
    pub(crate) fn append(&self) -> InFlight<'_> {
        self.appending.fetch_add(1, Ordering::Relaxed);
        InFlight(self)
    }

    /// Where [`REACHED`] names a file, appends to it a line for each of `states`: the name of the
    /// test this thread runs, the state, and how often it was reached, followed by `tallied` for
    /// a state that a soak does not require to be reached ([`Reached::tallied`]).
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written.
    pub(crate) fn write(&self, states: &[Reached]) {
        let Some(path) = std::env::var_os(REACHED) else {
            return;
        };
        let thread = std::thread::current();
        let test = thread.name().unwrap_or("unnamed");
        let reached = self.reached.lock();
        let lines: Vec<String> = states
            .iter()
            .map(|state| {
                let count = reached.get(state).copied().unwrap_or_default();
                let tallied = if state.tallied() { " tallied" } else { "" };
                format!("{test} {state:?} {count}{tallied}\n")
            })
            .collect();
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path);
        let written = file.and_then(|mut file| file.write_all(lines.concat().as_bytes()));
        written.unwrap_or_else(|error| panic!("`{}` is not written: {error}", path.display()));
    }
}

/// An append in flight, counted in [`Counts`] until it is dropped.
pub(crate) struct InFlight<'a>(&'a Counts);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.appending.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A fault applied by a schedule of faults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Two sites were partitioned from each other.
    Partition(Name, Name),
    /// The partition between two sites healed.
    Heal(Name, Name),
    /// A host stopped.
    Stop(Name),
    /// A host started again.
    Start(Name),
    /// Each message on the network began to be delayed by a time drawn up to this one. Zero ends
    /// the delays.
    Delay(Duration),
    /// Each message on the network began to be dropped with this chance, in percent. Zero ends
    /// the losses.
    Loss(u8),
}

/// A schedule of faults over some of a simulation's sites, drawn from its seed, that runs until
/// [`Faults::end`]. Every 200 ms to 2 s it may apply one fault: it partitions two sites, heals a
/// partition, stops a host if none is stopped, starts the stopped host, or begins or ends delaying
/// or dropping the network's messages. A site is a host, or the operator's, [`OPERATOR`], which
/// the schedule partitions but never stops.
pub struct Faults {
    hosts: Arc<Hosts>,
    network: net::Network,
    ids: BTreeMap<Name, EndpointId>,
    applied: Arc<Mutex<Vec<Fault>>>,
    _schedule: AbortOnDropHandle<()>,
}

impl std::fmt::Debug for Faults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Faults")
            .field("applied", &*self.applied.lock())
            .finish_non_exhaustive()
    }
}

impl Faults {
    /// Starts the schedule over the sites in `ids` of `hosts`, whose kernels are on `network`,
    /// drawn from `seed`, which counts the rare states it reaches in `counts`.
    pub(crate) fn new(
        (hosts, network): (Arc<Hosts>, net::Network),
        ids: BTreeMap<Name, EndpointId>,
        seed: u64,
        counts: Arc<Counts>,
    ) -> Faults {
        let applied: Arc<Mutex<Vec<Fault>>> = Arc::default();
        let schedule = Schedule {
            hosts: Arc::clone(&hosts),
            network: network.clone(),
            ids: ids.clone(),
            applied: Arc::clone(&applied),
            counts,
        };
        Faults {
            hosts,
            network,
            ids,
            applied,
            _schedule: AbortOnDropHandle::new(tokio::spawn(schedule.run(seed))),
        }
    }

    /// Ends the schedule: heals every partition between its sites, delays and drops no message,
    /// and starts each host it stopped. Returns the applied faults, in order.
    ///
    /// # Panics
    ///
    /// Panics if a host does not start.
    pub async fn end(self) -> Vec<Fault> {
        let Faults {
            hosts,
            network,
            ids,
            applied,
            _schedule,
        } = self;
        drop(_schedule);
        for a in ids.values() {
            for b in ids.values() {
                network.heal(*a, *b);
            }
        }
        network.delay(Duration::ZERO..Duration::ZERO);
        network.loss(0.0);
        for host in ids.keys().filter(|site| **site != OPERATOR) {
            if hosts.kernel(host).is_none() {
                let started = hosts.start(host).await;
                started.expect("the host starts");
            }
        }
        applied.lock().clone()
    }
}

/// The state of a running schedule of faults.
struct Schedule {
    hosts: Arc<Hosts>,
    network: net::Network,
    ids: BTreeMap<Name, EndpointId>,
    applied: Arc<Mutex<Vec<Fault>>>,
    counts: Arc<Counts>,
}

impl Schedule {
    /// Applies faults drawn from `seed` until it is aborted, recording each, and counts the rare
    /// states each step reaches.
    async fn run(self, seed: u64) {
        let mut random = StdRng::seed_from_u64(seed ^ 0x6661_756c_7473);
        let sites: Vec<Name> = self.ids.keys().cloned().collect();
        let hosts: Vec<Name> = sites
            .iter()
            .filter(|site| **site != OPERATOR)
            .cloned()
            .collect();
        let mut partitioned: Vec<(Name, Name)> = Vec::new();
        let mut stopped: Option<Name> = None;
        let (mut delayed, mut lossy) = (false, false);
        let network = &self.network;
        loop {
            let wait = random.random_range(200..2_000);
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let fault = match random.random_range(0..6) {
                0 if sites.len() > 1 => {
                    let a = random.random_range(0..sites.len());
                    let b = (a + random.random_range(1..sites.len())) % sites.len();
                    let (a, b) = (sites[a].clone(), sites[b].clone());
                    network.partition(self.ids[&a], self.ids[&b]);
                    partitioned.push((a.clone(), b.clone()));
                    Some(Fault::Partition(a, b))
                }
                1 if !partitioned.is_empty() => {
                    let (a, b) = partitioned.remove(random.random_range(0..partitioned.len()));
                    network.heal(self.ids[&a], self.ids[&b]);
                    Some(Fault::Heal(a, b))
                }
                2 if stopped.is_none() && !hosts.is_empty() => {
                    let host = hosts[random.random_range(0..hosts.len())].clone();
                    let appending = self.counts.appending.load(Ordering::Relaxed) > 0;
                    if appending && primary(&self.hosts).as_ref() == Some(&host) {
                        self.counts.reach(Reached::PrimaryStoppedMidAppend);
                    }
                    self.hosts.stop(&host).await;
                    stopped = Some(host.clone());
                    Some(Fault::Stop(host))
                }
                3 if stopped.is_some() => {
                    let host = stopped.take().expect("a host is stopped");
                    // A host lost or rebooted since it stopped has started again by itself.
                    if self.hosts.kernel(&host).is_none() {
                        let started = self.hosts.start(&host).await;
                        started.expect("the host starts");
                    }
                    Some(Fault::Start(host))
                }
                4 => {
                    let most = match delayed {
                        true => Duration::ZERO,
                        false => Duration::from_millis(random.random_range(1..=2_000)),
                    };
                    delayed = !delayed;
                    network.delay(Duration::ZERO..most);
                    Some(Fault::Delay(most))
                }
                5 => {
                    let percent = match lossy {
                        true => 0,
                        false => random.random_range(1..=50),
                    };
                    lossy = !lossy;
                    network.loss(f64::from(percent) / 100.0);
                    Some(Fault::Loss(percent))
                }
                _ => None,
            };
            if let Some(fault) = fault {
                self.applied.lock().push(fault);
            }
            if self.confirmation_cut_off(&hosts, &partitioned) {
                self.counts.reach(Reached::ConfirmationCutOff);
            }
        }
    }

    /// Returns whether one of `hosts` awaits its switch's confirmation while `partitioned`
    /// partitions it from the primary.
    fn confirmation_cut_off(&self, hosts: &[Name], partitioned: &[(Name, Name)]) -> bool {
        let Some(primary) = primary(&self.hosts) else {
            return false;
        };
        let cut = |host: &Name| {
            (partitioned.iter())
                .any(|(a, b)| (a, b) == (host, &primary) || (a, b) == (&primary, host))
        };
        let armed = |host: &Name| self.hosts.machine(host).armed();
        hosts.iter().any(|host| cut(host) && armed(host))
    }
}

/// Returns the primary that the newest declaration of a running kernel names.
fn primary(hosts: &Hosts) -> Option<Name> {
    let running = hosts.running().into_values();
    let declarations = running.filter_map(|kernel| kernel.declaration());
    let newest = declarations.max_by_key(|declaration| declaration.serial);
    newest.map(|declaration| declaration.database.clone())
}

/// The author that appends from a site, and what returns the database it appends through before
/// each append, if any.
pub(crate) type Appender = (Principal, Box<dyn Fn() -> Option<Database> + Send>);

/// Appends a numbered line from one site every 100 ms while a scenario runs, and records each
/// acknowledged append.
pub struct Ledger {
    author: Principal,
    acknowledged: Arc<Mutex<Vec<u64>>>,
    _appending: AbortOnDropHandle<()>,
}

impl Ledger {
    /// Starts appending as `author` through the database that `database` returns before each
    /// append, if any, counting each append in flight and each failed one in `counts`.
    pub(crate) fn new(
        author: Principal,
        database: impl Fn() -> Option<Database> + Send + 'static,
        counts: Arc<Counts>,
    ) -> Ledger {
        let acknowledged: Arc<Mutex<Vec<u64>>> = Arc::default();
        let recorded = Arc::clone(&acknowledged);
        let appender = author.clone();
        let appending = tokio::spawn(async move {
            for count in 0..u64::MAX {
                if let Some(database) = database() {
                    let client = database.client(appender.clone());
                    let topic = Topic::<Diagnostic, database::Client>::from(client);
                    let line = Diagnostic {
                        component: Name::from_static(LEDGER),
                        line: count.to_string(),
                        lost: 0,
                    };
                    let appended = {
                        let _in_flight = counts.append();
                        topic.publish(&line).await
                    };
                    match appended {
                        Ok(_) => recorded.lock().push(count),
                        Err(_) => counts.reach(Reached::AppendFailed),
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        Ledger {
            author,
            acknowledged,
            _appending: AbortOnDropHandle::new(appending),
        }
    }

    /// Stops appending, and returns the lines whose append the database acknowledged.
    #[must_use]
    pub fn stop(self) -> Acknowledged {
        Acknowledged {
            author: self.author,
            counts: self.acknowledged.lock().clone(),
        }
    }
}

impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ledger")
            .field("author", &self.author)
            .field("acknowledged", &self.acknowledged.lock().len())
            .finish_non_exhaustive()
    }
}

/// The lines of a stopped [`Ledger`] that the database acknowledged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acknowledged {
    author: Principal,
    /// The count of each acknowledged line, in the order of their appends.
    pub counts: Vec<u64>,
}

impl Acknowledged {
    /// Returns the count of each acknowledged line that `records`, events of
    /// `locket.diagnostic`, contain, in their order. It equals [`Acknowledged::counts`] where they
    /// contain each acknowledged line once, in order.
    #[must_use]
    pub fn found(&self, records: &[Record]) -> Vec<u64> {
        let appended = records.iter().filter(|record| record.author == self.author);
        let lines = appended.filter_map(|record| record.clone().decode::<Diagnostic>().ok()?.value);
        let counts = lines
            .filter(|line| line.component.as_str() == LEDGER)
            .filter_map(|line| line.line.parse().ok());
        counts.filter(|count| self.counts.contains(count)).collect()
    }
}
