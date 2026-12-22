//! The rehearsal of a change: the locket's hosts, in this process, move from the declaration that they
//! run to the new one, as the hosts themselves would.
//!
//! The run is a function of the two declarations and of what the makers find ([`Observed`]), on a
//! runtime of its own whose clock is paused. It reaches nothing outside the process: every program,
//! vendor and network is a stand-in of [`simulation`], and each host's files are in a temporary
//! directory. A maker there makes nothing. It finds what the log says was found, and logs what it would
//! make of it, so the log of a rehearsal is what the real one will tell.
//!
//! No key of the locket's is in it. A made-up one ([`stand`]) takes its place, with which each host's
//! id, key and sealed values are made again ([`Run::disguised`]). The makers in it have the made-up
//! locket's id, so nothing that a maker logs has the id in it. Nor does a run know what a secret says: one
//! that is sealed again shows as a change of the declaration, and not of the file that it becomes on a host.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use backon::Retryable as _;
use identity::{Format as _, Locket, Root, Seed};
use kernel::Message;
use manifest::Printed;
use schema::database::Topic;
use schema::declaration::{Declaration, Envelope, Item, Secret, Source, WASM, credential};
use schema::kernel::Status;
use schema::nix::StorePath;
use schema::thing::{Key, Look, Stage, Thing};
use schema::{Error, Event as _, Name, UserName, native};
use simulation::acme::{Directory as Acme, First};
use simulation::{Hosts, Installed, Net, Nix, Parts, Paused, Vendors};
use tokio::sync::oneshot;

use crate::change::Evaluated;
use crate::line::Line;
use crate::locketd::{Locketd, WAITS};
use crate::story::{Event, Events, Says};
use crate::{Exit, Machine, Simulated, deploy};

/// The seed of every run.
const SEED: u64 = 1;

/// The time in the simulation, which is the same in every run: that of a day in 2026.
const TIME: Duration = Duration::from_secs(1_798_000_000);

/// How long a run may take, in the simulation's time.
const LONGEST: Duration = Duration::from_secs(4 * 60 * 60);

/// How long a run may take, in the person's time. It takes seconds.
const LIMIT: Duration = Duration::from_secs(120);

/// A WebAssembly component that imports and exports nothing: its preamble alone.
const PLACEHOLDER: [u8; 8] = *b"\0asm\x0d\0\x01\0";

/// Returns the key that takes the place of the locket's in a simulation. It is no secret, and the same
/// in every run.
pub(crate) fn stand() -> Seed<Root> {
    let words = [["abandon"; 23].join(" "), "art".to_owned()].join(" ");
    Seed::from_words(&words).expect("the words of a key of zeros")
}

/// What the hosts and their makers say is, from which a run starts.
#[derive(Debug, Default)]
pub(crate) struct Observed {
    /// The newest event of each thing, as its maker finds it now, or as the log has it.
    things: BTreeMap<String, Thing>,
    /// The newest status of each host.
    statuses: Vec<Status>,
    /// The makers that settled the running declaration, and find otherwise now: a host lost its disk, or
    /// somebody else changed something.
    drifted: Vec<String>,
    /// What was not observed.
    pub(crate) notes: Vec<Line>,
}

impl Observed {
    /// Reads what the database that `locketd` reaches holds, and asks each maker of `running` what it
    /// finds of what `declaration` wants, each for at most `patience`.
    pub(crate) async fn read(
        locketd: &Locketd,
        running: &Declaration,
        declaration: &Declaration,
        patience: Duration,
    ) -> Observed {
        let mut observed = Observed::default();
        let read = async {
            let things = Topic::<Thing, _>::from(locketd.clone()).follow().await?;
            let statuses = Topic::<Status, _>::from(locketd.clone()).follow().await?;
            Ok::<_, Error>((things, statuses))
        };
        let body = schema::encode(declaration);
        let makers = running.hosts.keys().flat_map(|host| {
            let makers = running.makers(host);
            makers.map(move |maker| (host, maker))
        });
        let looks = makers.map(async |(host, maker)| {
            let look = Look {
                declaration: body.clone(),
            };
            let looked = locketd.ask(Some(maker), Some(host), Message::from(look));
            let why = match tokio::time::timeout(patience, looked).await {
                Ok(Ok(found)) => return Ok((host, maker, found.value)),
                Ok(Err(error)) => error.to_string(),
                Err(_) => "no answer".to_owned(),
            };
            Err(Line::note(format!(
                "{maker} on {host} cannot say what is there now, so this takes what it last found: {why}"
            )))
        });
        // Both at once, since a maker may need the database to look.
        let read = tokio::time::timeout(patience, read);
        let (read, looked) = futures::join!(read, futures::future::join_all(looks));
        match read {
            Ok(Ok((things, statuses))) => {
                let things = things.table().iter();
                let things = things.filter_map(|(_, thing)| thing.value.clone());
                observed.things = things.map(|thing| (thing.key.to_string(), thing)).collect();
                let statuses = statuses.table().iter();
                observed.statuses = statuses.filter_map(|(_, it)| it.value.clone()).collect();
            }
            read => {
                let why = match read {
                    Ok(Err(error)) => error.to_string(),
                    _ => {
                        let silent =
                            format!("the database on {} does not answer", running.database);
                        locketd.unanswered(silent)
                    }
                };
                let text = format!("this takes it that nothing is made yet: {why}");
                observed.notes.push(Line::warning(text));
            }
        }
        for looked in looked {
            match looked {
                Ok((host, maker, found)) => {
                    let found = found.iter().filter_map(|it| schema::decode(it).ok());
                    observed.looked(running, (host, maker), found.collect());
                }
                Err(note) => observed.notes.push(note),
            }
        }
        observed
    }

    /// Takes `found`, all that the maker finds now, in place of what the log says of the same places.
    fn looked(&mut self, running: &Declaration, (host, maker): (&Name, &Name), found: Vec<Thing>) {
        let own = Key {
            host: host.clone(),
            maker: maker.clone(),
            thing: None,
        };
        let own = own.to_string();
        let its = |thing: &Thing| thing.key.host == *host && thing.key.maker == *maker;
        let there = |thing: &Thing| Some((thing.key.thing.clone()?, thing.found.clone()?));
        let logged = self.things.values().filter(|thing| its(thing));
        let logged: BTreeMap<_, _> = logged.filter_map(there).collect();
        let now: BTreeMap<_, _> = found.iter().filter_map(there).collect();
        let settled = self.things.get(&own);
        let settled = settled.filter(|own| own.serial == running.serial);
        if settled.is_some_and(|own| own.stage == Stage::Settled) && logged != now {
            self.drifted.push(own);
        }
        let places: BTreeSet<_> = now.keys().map(|at| at.place.clone()).collect();
        self.things.retain(|_, thing| {
            let at = thing.key.thing.as_ref();
            !its(thing) || !at.is_some_and(|at| places.contains(&at.place))
        });
        let found = found.into_iter();
        self.things
            .extend(found.map(|thing| (thing.key.to_string(), thing)));
    }

    /// Returns why `running` is worth deploying again as it is, if it is: something of it was refused,
    /// which is not made again before a later declaration, or is no longer as it was made, so that what
    /// the log says of it is no proof that a host runs it.
    pub(crate) fn again(&self, running: &Declaration) -> Option<String> {
        let refused = self.things.values().find_map(|thing| match &thing.stage {
            Stage::Refused(..) if thing.serial == running.serial => Some(thing.key.to_string()),
            _ => None,
        });
        let refused = refused.map(|thing| format!("`{thing}` was refused"));
        let drifted = self.drifted.first();
        refused.or_else(|| drifted.map(|maker| format!("`{maker}` finds otherwise now")))
    }

    /// Returns each host of `running`, whose envelope is `envelope`, that does not run it yet, and none
    /// where no host's status was read.
    pub(crate) fn behind(&self, envelope: &Envelope, running: &Declaration) -> Vec<Name> {
        if self.statuses.is_empty() {
            return Vec::new();
        }
        let runs = |host: &Name| {
            let status = self.statuses.iter().find(|status| status.host == *host);
            status.is_some_and(|status| status.digest.as_ref() == Some(&envelope.digest))
        };
        let hosts = running.hosts.keys().filter(|host| !runs(host));
        hosts.cloned().collect()
    }
}

/// Runs the change of `evaluated` from `running` to `to` in the simulation, from what `observed` says
/// is. Returns each event of it, and what the person ought to know of what the simulation leaves out.
/// Dropping the future ends the run.
///
/// # Errors
///
/// Returns an error if the simulation does not start, a declaration does not run in it, or it does not
/// end within [`LIMIT`].
pub(crate) async fn run(
    machine: &Machine,
    evaluated: Evaluated,
    running: &Declaration,
    to: &Declaration,
    observed: Observed,
) -> Result<(Vec<Event>, Vec<Line>)> {
    let run = Run {
        release: machine.release.clone()?.components,
        root: machine.root.clone(),
        evaluated,
        running: running.clone(),
        to: to.clone(),
        observed,
    };
    let (cancel, cancelled) = oneshot::channel::<()>();
    let (ending, ended) = mpsc::channel::<()>();
    let _running = Running(Some(cancel), ended);
    // A blocking thread, for which the clock of a caller's own paused runtime waits.
    let ran = tokio::task::spawn_blocking(move || {
        let _ending = ending;
        let directory = tempfile::tempdir().context("failed to create a directory")?;
        let path = directory.path().canonicalize()?;
        let ran = simulation::run(SEED, async {
            tokio::select! {
                ran = tokio::time::timeout(LONGEST, run.within(&path)) => {
                    ran.context("the hosts still move after four hours")?
                }
                _ = cancelled => Err(anyhow!("the simulation was interrupted")),
            }
        });
        directory.close().context("failed to remove a directory")?;
        ran.context("failed to start a runtime")?
    });
    let ran = tokio::time::timeout(LIMIT, ran).await;
    ran.context("the simulation did not end within two minutes")?
        .context("the simulation failed")?
}

/// A run on a thread of its own, which ends when this is dropped.
struct Running(Option<oneshot::Sender<()>>, mpsc::Receiver<()>);

impl Drop for Running {
    /// Ends the run, and waits until it has removed its directory, unless it goes in circles.
    fn drop(&mut self) {
        drop(self.0.take());
        let _ended = self.1.recv_timeout(Duration::from_secs(5));
    }
}

/// What a run needs.
struct Run {
    /// The release's components.
    release: PathBuf,
    /// The directory that the store paths nix printed are under.
    root: PathBuf,
    evaluated: Evaluated,
    running: Declaration,
    to: Declaration,
    observed: Observed,
}

impl Run {
    /// Runs the change with the hosts' files in `path`.
    async fn within(self, path: &Path) -> Result<(Vec<Event>, Vec<Line>)> {
        let stand = stand();
        let locket = stand.child(&self.to.locket);
        let acme = Acme::new(First::Lasting, &stand, TIME);
        let release = path.join("release");
        simulation::release(&self.release, &release, &acme)?;
        let running = bare(self.disguised(&self.running, &locket));
        let mut to = self.disguised(&self.to, &locket);
        simulation::point(&mut to, &acme);
        let (host, user) = person(&running, &to)?;
        let hosts = self.hosts(path, release, acme)?;
        let before = Envelope::seal(&running, &locket);
        for (name, _) in running.hosts.iter().chain(&to.hosts) {
            if hosts.kernel(name).is_none() {
                hosts.start(name).await?;
                let kernel = hosts.kernel(name).context("a host that started")?;
                kernel.declare(before.clone())?;
            }
        }
        // The log still has what a host that left the locket said, and one that joins it again has
        // nothing of that. The database takes no event of it before the change either.
        let things = self.observed.things.values();
        for thing in things.filter(|thing| running.hosts.contains_key(&thing.key.host)) {
            if let Some(kernel) = hosts.kernel(&thing.key.host) {
                let things = Topic::<Thing, _>::from(kernel.database(&native::KERNEL));
                // The database opens after its host has started.
                let set = (|| things.set(thing)).retry(WAITS);
                set.when(|error| matches!(error, Error::Retry(_))).await?;
            }
        }
        let machine = Simulated {
            key: path.join("no-key"),
            hosts,
            host,
            user,
        };
        let locketd = Locketd::new(Arc::new(machine));
        let envelope = deploy::hand(&locketd, &before.envelope, &to).await?;
        let mut told = Vec::new();
        let exit = deploy::follow(&locketd, &envelope, &to, &mut told).await?;
        let topics = [Status::TOPIC, Thing::TOPIC];
        let all = schema::database::Start::All;
        let events = Events::new(&locketd, &topics, all).held().await?;
        let new = events.into_iter().filter(|event| match &event.says {
            Says::Makes(thing) => thing.serial == to.serial,
            _ => true,
        });
        let events: Vec<Event> = new.collect();
        let refused = events.iter().any(|event| {
            matches!(&event.says, Says::Makes(thing) if matches!(thing.stage, Stage::Refused(..)))
        });
        if exit != Exit::Converged && !refused {
            let told = String::from_utf8_lossy(&told);
            let last = told.lines().last().unwrap_or("no host said anything");
            let last = anstream::adapter::strip_str(last).to_string();
            return Err(anyhow!("{last}"));
        }
        Ok((events, self.unsimulated()))
    }

    /// Creates the hosts of both declarations in `path`, none of them running, each on the system that
    /// it runs and with the addresses that it was last seen to have.
    fn hosts(&self, path: &Path, release: PathBuf, acme: Acme) -> Result<Arc<Hosts>> {
        let placeholder = path.join("placeholder.wasm");
        std::fs::write(&placeholder, PLACEHOLDER)?;
        let nix = Nix::new(
            self.evaluated.directory.clone(),
            Arc::new(Store {
                locket: self.evaluated.files.locket.clone(),
                printed: self.evaluated.printed.clone(),
                root: self.root.clone(),
                placeholder,
            }),
        );
        nix.declared(&self.running)?;
        nix.declared(&self.to)?;
        let statuses = self.observed.statuses.iter();
        let addresses: BTreeMap<_, _> = statuses.map(|it| (&it.host, &it.addresses)).collect();
        let installed = self.to.hosts.iter().chain(&self.running.hosts);
        let installed = installed.map(|(name, host)| {
            let machine = Installed {
                platform: host.platform,
                system: host.system.as_ref().map(|system| system.path.clone()),
                addresses: addresses.get(name).copied().cloned().unwrap_or_default(),
            };
            (name.clone(), machine)
        });
        Ok(Hosts::new(Parts {
            directory: path.to_owned(),
            root: stand(),
            locket: self.to.locket.clone(),
            endpoints: Arc::new(net::Network::new(SEED)),
            release,
            seed: SEED,
            clock: Paused::new(TIME),
            skew: Duration::ZERO,
            nix,
            installed: installed.collect(),
            vendors: Arc::new(Vendors::new(SEED, acme)),
            net: Arc::new(Net::default()),
        }))
    }

    /// Returns `declaration` with what the made-up locket `locket` makes of each host in place of what
    /// the locket's key made: its id and the key of its files, and a stand-in for each secret. The public
    /// key of its tokens stays, which a maker compares with what a vendor has. Each maker is told that
    /// it makes nothing.
    fn disguised(&self, declaration: &Declaration, locket: &Seed<Locket>) -> Declaration {
        let files = stand().files_key();
        let mut declaration = declaration.clone();
        for (name, host) in &mut declaration.hosts {
            let seed = locket.child(name);
            host.id = seed.id();
            host.key = files.share(&seed).encode();
        }
        for host in declaration.hosts.keys().cloned().collect::<Vec<_>>() {
            let makers: Vec<Name> = declaration.makers(&host).cloned().collect();
            for maker in makers {
                if let Some(maker) = declaration.components.get_mut(&maker) {
                    let settings = &mut maker.instance.settings;
                    settings.insert(schema::setting::REHEARSAL.to_owned(), "true".to_owned());
                }
            }
        }
        for (component, declared) in &mut declaration.components {
            for (item, Item(hosts)) in &mut declared.sealed {
                for (host, secret) in hosts {
                    match secret {
                        Secret::File { path, sealed } => {
                            *sealed = files.seal(path, STAND_IN).encode();
                        }
                        Secret::Sealed(sealed) => {
                            let seed = locket.child(host);
                            let configured = &self.evaluated.files.locket;
                            let mut guests = configured.hosts.keys();
                            let guest = guests.find(|guest| credential(guest) == *item);
                            let value = guest.map_or(STAND_IN.to_vec(), |guest| {
                                configured.credential(&stand(), guest).to_bytes().to_vec()
                            });
                            *sealed = Item::seal(&seed, component, item, &value);
                        }
                        Secret::Password(_) | Secret::Key(_) => {}
                    }
                }
            }
        }
        declaration
    }

    /// Returns a note for what the simulation leaves out.
    fn unsimulated(&self) -> Vec<Line> {
        let builds = self.to.components.iter();
        let builds = builds.filter_map(|(name, component)| Some((name, component.built()?)));
        let unbuilt = builds.filter(|(_, built)| component(&self.root, &built.path).is_none());
        let unbuilt: Vec<&str> = unbuilt.map(|(name, _)| name.as_str()).collect();
        if unbuilt.is_empty() {
            return Vec::new();
        }
        let text = format!(
            "not built on this machine, so this does not run their code: {}",
            unbuilt.join(", ")
        );
        vec![Line::note(text)]
    }
}

/// The value of each secret in a simulation.
const STAND_IN: &[u8] = b"stand-in";

/// Returns `declaration` with the kernel's own components alone.
fn bare(mut declaration: Declaration) -> Declaration {
    let components = &mut declaration.components;
    components.retain(|_, component| component.instance.source == Source::Native);
    declaration
}

/// Returns a user of a host in both `running` and `to` who may deploy, and the host.
///
/// # Errors
///
/// Returns an error if there is none: nobody could deploy after this change.
fn person(running: &Declaration, to: &Declaration) -> Result<(Name, UserName)> {
    let mut people = running.hosts.iter().flat_map(|(name, host)| {
        let users = host.users.iter();
        users.map(move |user| (name, user))
    });
    let both = |(host, user): &(&Name, &UserName)| {
        [running, to].iter().all(|it| it.has(host, user).is_ok())
    };
    let (host, user) = people
        .find(both)
        .context("no user of a host may deploy after this change")?;
    Ok((host.clone(), user.clone()))
}

/// The locket's directory as nix evaluated it, for the simulation's nix.
struct Store {
    locket: manifest::Locket,
    printed: Printed,
    /// The directory that store paths are under.
    root: PathBuf,
    /// The component that takes the place of an app that is not built on this machine.
    placeholder: PathBuf,
}

impl simulation::Files for Store {
    fn locket(&self) -> manifest::Locket {
        self.locket.clone()
    }

    fn printed(&self) -> Result<Printed, String> {
        Ok(self.printed.clone())
    }

    fn source(&self, source: &StorePath) -> PathBuf {
        under(&self.root, source)
    }

    fn component(&self, path: &StorePath) -> PathBuf {
        component(&self.root, path).unwrap_or_else(|| self.placeholder.clone())
    }
}

/// Returns where the store path `path` is read below `root`.
fn under(root: &Path, path: &StorePath) -> PathBuf {
    root.join(path.as_str().trim_start_matches('/'))
}

/// Returns the WebAssembly of the app's build `path` below `root`, or `None` if it is not built there.
fn component(root: &Path, path: &StorePath) -> Option<PathBuf> {
    Some(under(root, path).join(WASM)).filter(|file| file.is_file())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use schema::nix::NIXOS;
    use schema::test::{GUEST, declaration};
    use schema::thing::{At, Key, Stage, Thing, Whose};

    use super::Observed;

    #[test]
    fn a_declaration_is_deployed_again_where_a_maker_that_settled_it_finds_otherwise() {
        let running = declaration();
        let thing = |name: Option<&str>, found: Option<&str>| Thing {
            key: Key {
                host: GUEST,
                maker: NIXOS,
                thing: name.map(|name| At {
                    place: "guest".to_owned(),
                    name: name.to_owned(),
                }),
            },
            serial: running.serial,
            found: found.map(str::to_owned),
            outputs: BTreeMap::new(),
            whose: Whose::Ours,
            stage: Stage::Settled,
        };
        let observed = |now: Vec<Thing>| {
            let logged = [thing(None, None), thing(Some("system"), Some("new"))];
            let mut observed = Observed {
                things: logged.map(|it| (it.key.to_string(), it)).into(),
                ..Observed::default()
            };
            observed.looked(&running, (&GUEST, &NIXOS), now);
            observed.again(&running)
        };
        assert_eq!(observed(vec![thing(Some("system"), Some("new"))]), None);
        for otherwise in [Vec::new(), vec![thing(Some("system"), Some("image"))]] {
            let why = "`guest/nixos` finds otherwise now".to_owned();
            assert_eq!(observed(otherwise), Some(why));
        }
    }
}
