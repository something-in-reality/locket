//! [`Change`], a deploy of the locket's files run in the simulation from an [`Observation`].
//!
//! The run is a function of the files, the observation and [`SEED`]. It takes place in this
//! process, on a runtime of its own whose clock is paused at the time of the observation, and
//! reaches nothing outside it: every program, vendor and network is a stand-in of
//! [`simulation`], and each host's files are in a temporary directory that only this user reads and
//! that is removed when the run ends. It uses the person's key, so what the observation holds
//! sealed opens as it does on the hosts.
//!
//! Each host of the running declaration starts on the system it was observed to run, and is handed
//! that declaration; once every host runs it, the command deploys the files as `locket deploy
//! --yes` does. [`Ran`] is what followed.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use http::{StatusCode, Uri};
use identity::{Locket, Root, Seed};
use manifest::{Class, Printed};
use schema::database::{Start, Topic};
use schema::declaration::{Declaration, Envelope, WASM};
use schema::edge::Table;
use schema::nix::StorePath;
use schema::thing::Thing;
use schema::{Hostname, Name};
use simulation::acme::{Directory as Acme, First};
use simulation::machine::Op;
use simulation::{Boot, Hosts, Installed, Net, Nix, Parts, Paused, Vendors};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::deploy::{Consent, deploy};
use crate::files::Directory;
use crate::line::{Line, Mark};
use crate::observation::{Observation, certificates};
use crate::operator::{self, HANDED, Local, Within, hand};
use crate::watch;
use crate::{Address, Attached, Exit, Machine, Operator, Simulated, Terminal, report};

/// The seed of every run.
const SEED: u64 = 1;

/// How long the locket runs after every host has the declaration, before it is looked at: what a
/// deploy leaves to the hosts, such as ordering a certificate, takes up to a minute to begin.
const SETTLE: Duration = Duration::from_secs(180);

/// How long the locket has to answer a request that is expected to be answered.
const ANSWERED: Duration = Duration::from_secs(30);

/// The place that a request expected to be answered comes from, and its address, of the network
/// that RFC 5737 reserves for documentation.
const CLIENT: (&str, [u8; 4]) = ("client", [198, 51, 100, 7]);

/// A WebAssembly component that imports and exports nothing: its preamble alone.
const PLACEHOLDER: [u8; 8] = *b"\0asm\x0d\0\x01\0";

/// A deploy of the locket's files, to run in the simulation.
pub(crate) struct Change {
    /// The locket's directory, whose sealed files the run opens.
    pub(crate) directory: Directory,
    /// What nix evaluated the directory to.
    pub(crate) printed: Printed,
    /// The path of the key file.
    pub(crate) key: PathBuf,
    /// The directory that the store paths nix prints are under.
    pub(crate) root: PathBuf,
    /// The components of the release.
    pub(crate) release: PathBuf,
    /// What the run starts from.
    pub(crate) observation: Observation,
    /// What each system that the files evaluate to boots, by its derivation, where it is known.
    pub(crate) boots: BTreeMap<StorePath, Boot>,
    /// Each URL that is requested once the change is deployed.
    pub(crate) asked: Vec<Uri>,
}

/// What a deploy did in the simulation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ran {
    /// The plan that the command showed, by line.
    pub(crate) planned: Vec<String>,
    /// What the hosts and the CA did beyond the plan, and what went wrong.
    pub(crate) did: Vec<Line>,
    /// What the run assumed because it was not observed, or is not simulated.
    pub(crate) assumed: Vec<Line>,
    /// The status of the locket's answer at each URL that answered.
    pub(crate) answers: BTreeMap<String, StatusCode>,
    /// How the deploy ended: [`Exit::Converged`] once every host ran the declaration and each
    /// of its components.
    pub(crate) exit: Exit,
}

/// A run on a thread of its own, which ends when this is dropped.
struct Running {
    cancel: Option<oneshot::Sender<()>>,
    ended: mpsc::Receiver<()>,
}

impl Drop for Running {
    /// Ends the run, and waits until it has removed its directory.
    fn drop(&mut self) {
        drop(self.cancel.take());
        let _ended = self.ended.recv();
    }
}

impl Change {
    /// Runs the change, and returns what it did. Dropping the future ends the run.
    ///
    /// # Errors
    ///
    /// Returns an error if the simulation does not start, or the running declaration does not run in
    /// it.
    pub(crate) async fn run(self) -> Result<Ran> {
        let (cancel, cancelled) = oneshot::channel::<()>();
        let (ending, ended) = mpsc::channel::<()>();
        let _running = Running {
            cancel: Some(cancel),
            ended,
        };
        // A blocking thread, for which the clock of a caller's own paused runtime waits.
        let ran = tokio::task::spawn_blocking(move || {
            let _ending = ending;
            let directory = tempfile::tempdir().context("failed to create a directory")?;
            let path = directory.path().canonicalize()?;
            let ran = simulation::run(SEED, async {
                tokio::select! {
                    ran = self.within(&path) => ran,
                    _ = cancelled => Err(anyhow!("the simulation was interrupted")),
                }
            });
            directory.close().context("failed to remove a directory")?;
            ran.context("failed to start a runtime")?
        });
        ran.await.context("the simulation failed")?
    }

    /// Runs the change in the simulation, whose files are in `path`.
    async fn within(&self, path: &Path) -> Result<Ran> {
        let key = || Seed::<Root>::read(&self.key).context("failed to read the key");
        let root = key()?;
        let seed = root.child(&self.directory.files.locket.name);
        let acme = Acme::new(First::Lasting, &root, self.observation.at);
        let running = self.running(&seed, &acme)?;
        let running = running.as_ref();
        let release = path.join("release");
        simulation::release(&self.release, &release, &acme)?;
        let (hosts, unmodelled) = self.hosts(path, release, key()?, acme, running)?;
        let on = Simulated {
            hosts: Arc::clone(&hosts),
            machine: Name::from_static("operator"),
            root: path.join("command"),
            key: self.key.clone(),
        };
        std::fs::create_dir_all(&on.root)?;
        hosts.nix().root(&on.machine, on.root.clone())?;
        for host in self.started(running) {
            hosts.start(&host).await?;
        }
        let machine = on.machine("observer", Arc::new(Nobody));
        let address = Address::from(&self.directory.files.locket);
        let operator = Operator::new(&root, address, &machine);
        let local = operator.kernel(BTreeMap::new()).await?;
        let certified = match running {
            Some(running) => begin(&local, running, &seed).await?,
            None => BTreeSet::new(),
        };
        let before = self.operations(&hosts, running);
        let settled = things(&local).await?.len();

        let command = on.machine("command", Arc::new(Nobody));
        let (planned, mut failed, mut exit) = self.deploy(&command).await?;
        tokio::time::sleep(SETTLE).await;
        let (declared, _) = operator.running(&local).await?;
        let declared = declared.map(|running| running.declaration);
        let declared = declared.as_ref();
        if let (Exit::Converged, Some(declared)) = (exit, declared) {
            let mut shown = Vec::new();
            exit = watch::follow(&local, declared, &BTreeSet::new(), &mut shown).await?;
            failed.extend(failures(&shown));
        }
        let mut did = Vec::new();
        for (host, ops) in self.operations(&hosts, running) {
            let earlier = before.get(&host).map_or(0, Vec::len);
            did.extend(operations(&host, &ops, earlier));
        }
        let made = things(&local).await?.split_off(settled);
        did.extend(made.iter().filter_map(watch::made).filter(|line| {
            // A failure that the maker got over is no change.
            matches!(line, Line::Change(..))
        }));
        let issued = match declared {
            Some(_) => certificates(&local.database()).await.unwrap_or_default(),
            None => BTreeSet::new(),
        };
        did.extend(issued.difference(&certified).map(|name| {
            let text = format!("certificate for {name}, if the CA issues it");
            Line::change(Mark::New, text)
        }));
        did.extend(failed);
        let mut answers = BTreeMap::new();
        for url in &self.asked {
            if let Some(status) = answer(&hosts, url).await {
                answers.insert(url.to_string(), status);
            }
        }
        let mut assumed = self.unobserved(running, &certified);
        assumed.extend(self.unbooted(running));
        assumed.extend(self.unsimulated(declared, &issued, unmodelled));
        Ok(Ran {
            planned,
            did,
            assumed,
            answers,
            exit,
        })
    }

    /// Returns the running declaration, whose component that orders certificates orders them from
    /// `acme`.
    ///
    /// # Errors
    ///
    /// Returns an error if the locket's seed `seed` did not sign the declaration, or this version of the
    /// command does not read its format.
    fn running(&self, seed: &Seed<Locket>, acme: &Acme) -> Result<Option<Declaration>> {
        let Some(signed) = &self.observation.running else {
            return Ok(None);
        };
        let opened = signed.open(&seed.id());
        let mut declaration = opened.context("failed to read the running declaration")?;
        simulation::point(&mut declaration, acme);
        Ok(Some(declaration))
    }

    /// Creates the hosts in `path`, none of them running, with `running`'s store paths in their
    /// stores and the vendors' accounts as they were read. Returns them with each URI whose
    /// response the stand-ins do not model.
    ///
    /// # Errors
    ///
    /// Returns an error if a token does not open or a file cannot be written.
    fn hosts(
        &self,
        path: &Path,
        release: PathBuf,
        root: Seed<Root>,
        acme: Acme,
        running: Option<&Declaration>,
    ) -> Result<(Arc<Hosts>, BTreeSet<String>)> {
        let placeholder = path.join("placeholder.wasm");
        std::fs::write(&placeholder, PLACEHOLDER)?;
        let files = Evaluated {
            locket: self.directory.files.locket.clone(),
            printed: self.printed.clone(),
            root: self.root.clone(),
            placeholder,
        };
        let nix = Nix::new(self.directory.path.clone(), Arc::new(files));
        if let Some(running) = running {
            nix.declared(running)?;
        }
        for (path, boot) in self.booted(running).into_values().flatten().flatten() {
            nix.boot(&path, boot);
        }
        let observed = &self.observation;
        let installed = running.into_iter().flat_map(|running| &running.hosts);
        let installed = installed.map(|(name, host)| {
            let declared = host.system.as_ref().map(|system| &system.path);
            let addresses = observed.statuses.get(name).map(|status| &status.addresses);
            let machine = Installed {
                platform: host.platform,
                system: observed.system(name).or(declared).cloned(),
                addresses: addresses.cloned().unwrap_or_default(),
            };
            (name.clone(), machine)
        });
        let tokens = self.directory.tokens(&root)?;
        let locket = &self.directory.locket;
        let (vendors, unmodelled) = Vendors::observed(acme, locket, &tokens, &observed.reads);
        let net = Net::default();
        net.place(CLIENT.0, BTreeSet::from([CLIENT.1.into()]));
        let hosts = Hosts::new(Parts {
            directory: path.to_owned(),
            root,
            locket: self.directory.files.locket.name.clone(),
            endpoints: Arc::new(net::Network::new(SEED)),
            release,
            seed: SEED,
            clock: Paused::new(observed.at),
            skew: Duration::ZERO,
            nix,
            installed: installed.collect(),
            vendors: Arc::new(vendors),
            net: Arc::new(net),
        });
        Ok((hosts, unmodelled))
    }

    /// Returns each NixOS host of the files whose system the change replaces, with what the system
    /// in `running`, the running declaration, and the new one boot, or `None` where either is not
    /// known.
    fn booted(
        &self,
        running: Option<&Declaration>,
    ) -> BTreeMap<Name, Option<[(StorePath, Boot); 2]>> {
        let locket = &self.directory.files.locket.name;
        let evaluated = self.printed.hosts.get(locket).into_iter().flatten();
        let linux = evaluated.filter(|(_, host)| Class::from(host.platform) == Class::Nixos);
        let replaced = linux.filter_map(|(name, host)| {
            let old = running.and_then(|running| running.hosts.get(name)?.system.as_ref());
            let new = &host.system;
            if old.is_some_and(|old| old.path == new.path) {
                return None;
            }
            let boots = || {
                let old = old?;
                let from = self.observation.boots.get(&old.derivation.path)?;
                let to = self.boots.get(&new.derivation)?;
                Some([
                    (old.path.clone(), from.clone()),
                    (new.path.clone(), to.clone()),
                ])
            };
            Some((name.clone(), boots()))
        });
        replaced.collect()
    }

    /// Returns the hosts whose machines exist before the change: those of `running`, the running
    /// declaration, and each other host that responded.
    fn started(&self, running: Option<&Declaration>) -> BTreeSet<Name> {
        let declared = running.into_iter().flat_map(|running| running.hosts.keys());
        let responded = self.observation.serials.keys();
        declared.chain(responded).cloned().collect()
    }

    /// Returns what each running host of `running`, the running declaration, or of the files has done
    /// to its machine so far.
    fn operations(&self, hosts: &Hosts, running: Option<&Declaration>) -> BTreeMap<Name, Vec<Op>> {
        let declared = running.into_iter().flat_map(|running| running.hosts.keys());
        let names = declared.chain(self.directory.files.locket.hosts.keys());
        let names = names.filter(|name| hosts.kernel(name).is_some());
        names
            .map(|name| (name.clone(), hosts.machine(name).ops()))
            .collect()
    }

    /// Deploys the files on `machine`, as `locket deploy --yes` does. Returns the lines of the
    /// plan, each error it printed after the plan, and how it ended.
    async fn deploy(&self, machine: &Machine) -> Result<(Vec<String>, Vec<Line>, Exit)> {
        let within = Within::new(Some(self.directory.path.clone()), &machine.working);
        let mut shown = Vec::new();
        let deployed = deploy(machine, &within, Consent::Yes, &mut shown).await;
        let text = String::from_utf8_lossy(&shown);
        let (planned, rest): (Vec<&str>, Vec<&str>) = {
            let lines: Vec<&str> = text.lines().collect();
            let progress = lines.iter().position(|line| plain(line).starts_with(' '));
            let (planned, rest) = lines.split_at(progress.unwrap_or(lines.len()));
            (planned.to_vec(), rest.to_vec())
        };
        let mut errors = failures(rest.join("\n").as_bytes());
        let exit = match deployed {
            Ok(exit) => exit,
            Err(error) => {
                errors.extend(failures(report(&error).as_bytes()));
                Exit::Failed
            }
        };
        let planned = planned.into_iter().map(str::to_owned).collect();
        Ok((planned, errors, exit))
    }

    /// Returns a warning for each thing that the run assumed of `running`, the running declaration,
    /// before the change: that a host runs, that it runs its system, and that a name has a
    /// certificate, as those in `certified` had.
    fn unobserved(
        &self,
        running: Option<&Declaration>,
        certified: &BTreeSet<Hostname>,
    ) -> Vec<Line> {
        let observed = &self.observation;
        let mut assumed = Vec::new();
        for (name, host) in running.into_iter().flat_map(|running| &running.hosts) {
            let declared = host.system.as_ref().map(|system| &system.path);
            if !observed.serials.contains_key(name) {
                assumed.push(format!(
                    "{name} did not respond: the diff assumes that it runs"
                ));
            } else if observed.system(name) != declared {
                assumed.push(format!(
                    "{name} was not observed to run its declared system: the diff assumes that it \
                     switches to it first"
                ));
            }
        }
        for name in certified.difference(&observed.certificates) {
            assumed.push(format!(
                "`{name}` was not observed to have a certificate: the diff assumes that it gets \
                 one first"
            ));
        }
        assumed.into_iter().map(Line::warning).collect()
    }

    /// Returns a note of the hosts that may restart where the run shows no restart: those of which it
    /// is not known what the system in `running`, the running declaration, or the new one boots, and
    /// those whose two systems boot the same, which restart if one of their mounts changed.
    fn unbooted(&self, running: Option<&Declaration>) -> Vec<Line> {
        let (mut unknown, mut same) = (Vec::new(), Vec::new());
        for (name, boots) in self.booted(running) {
            match boots {
                None => unknown.push(name.to_string()),
                Some([(_, from), (_, to)]) if from == to => same.push(name.to_string()),
                Some(_) => {}
            }
        }
        let mut notes = Vec::new();
        if !unknown.is_empty() {
            notes.push(format!(
                "whether these hosts restart was not observed, as what they boot now is not known: {}",
                unknown.join(", ")
            ));
        }
        if !same.is_empty() {
            notes.push(format!(
                "these hosts restart only if one of their mounts changes, which was not observed: {}",
                same.join(", ")
            ));
        }
        notes.into_iter().map(Line::note).collect()
    }

    /// Returns a note for what the simulation of `declared`, the declaration that was deployed,
    /// leaves out: each app whose build is not on this machine; each name with no certificate, the
    /// CA having `issued` those of the others; and each of `unmodelled`, the URIs whose responses
    /// the stand-ins do not model.
    fn unsimulated(
        &self,
        declared: Option<&Declaration>,
        issued: &BTreeSet<Hostname>,
        unmodelled: BTreeSet<String>,
    ) -> Vec<Line> {
        let mut notes = Vec::new();
        let components = declared
            .into_iter()
            .flat_map(|declared| &declared.components);
        for (name, built) in components.filter_map(|(name, app)| Some((name, app.built()?))) {
            if build(&self.root, &built.path).is_none() {
                notes.push(format!(
                    "`{name}` is not built on this machine: the diff does not run its code"
                ));
            }
        }
        let served = declared.and_then(|declared| Table::of(declared).ok());
        for name in served.iter().flat_map(Table::names) {
            if !issued.contains(name) && !self.observation.certificates.contains(name) {
                notes.push(format!(
                    "no zone of the locket's accounts has `{name}`: whether it resolves and gets a \
                     certificate was not observed"
                ));
            }
        }
        notes.extend(
            unmodelled
                .into_iter()
                .map(|uri| format!("what a provider read from `{uri}` is not simulated")),
        );
        notes.into_iter().map(Line::note).collect()
    }
}

/// The locket's directory as nix evaluated it once, for the simulation's nix.
struct Evaluated {
    locket: manifest::Locket,
    printed: Printed,
    /// The directory that store paths are under.
    root: PathBuf,
    /// The component that takes the place of an app that is not built on this machine.
    placeholder: PathBuf,
}

impl simulation::Files for Evaluated {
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
        build(&self.root, path).unwrap_or_else(|| self.placeholder.clone())
    }
}

/// Returns where the store path `path` is read below `root`.
fn under(root: &Path, path: &StorePath) -> PathBuf {
    root.join(path.as_str().trim_start_matches('/'))
}

/// Returns the WebAssembly of the app's build `path`, below `root`, or `None` if it is not built
/// there.
fn build(root: &Path, path: &StorePath) -> Option<PathBuf> {
    Some(under(root, path).join(WASM)).filter(|file| file.is_file())
}

/// Hands `running` to its hosts and publishes it, signed by `seed`. Once every host runs it and has
/// settled, returns each name with a certificate.
///
/// # Errors
///
/// Returns an error if a host does not run it.
async fn begin(
    local: &Local,
    running: &Declaration,
    seed: &Seed<Locket>,
) -> Result<BTreeSet<Hostname>> {
    let signed = Envelope::seal(running, seed);
    let declared = local.kernel.declare(signed.clone());
    declared.map_err(|error| anyhow!(error).context("kernel rejected the declaration"))?;
    let hosts: Vec<Name> = running.hosts.keys().cloned().collect();
    hand(&local.kernel, &hosts, &signed, |_| HANDED).await;
    let expected = schema::database::Expected::of(None);
    let published = operator::publish(local, &signed, expected).await;
    let published = published.context("failed to publish the running declaration")?;
    published.map_err(|_| anyhow!("the simulated database is not empty"))?;
    let mut shown = Vec::new();
    let followed = watch::follow(local, running, &BTreeSet::new(), &mut shown).await?;
    if followed != Exit::Converged {
        let shown = String::from_utf8_lossy(&shown);
        let last = shown.lines().last().map(plain).unwrap_or_default();
        return Err(anyhow!("{}", last.trim())
            .context("the running declaration does not run in the simulation"));
    }
    tokio::time::sleep(SETTLE).await;
    Ok(certificates(&local.database()).await?)
}

/// Returns the lines of a diff for what `host` did in `ops` after the first `earlier`: each system it
/// activated, reverted to or restarted into. An operation that only prepares or confirms a switch has
/// none.
fn operations(host: &Name, ops: &[Op], earlier: usize) -> Vec<Line> {
    let mut installed = None;
    let mut lines = Vec::new();
    for (at, op) in ops.iter().enumerate() {
        let text = match (op, installed) {
            (Op::Installed(system), _) => {
                installed = Some(system);
                continue;
            }
            (Op::Activated(system), _) => {
                format!("{host} switches to {system}, if it builds and activates")
            }
            (Op::Reverted(system), _) => format!("{host} reverts to {system}"),
            (Op::Rebooted, Some(system)) => {
                format!("{host} restarts into {system}, if it builds and boots")
            }
            (Op::Rebooted, None) => format!("{host} restarts"),
            (Op::Profile(_) | Op::Armed(_) | Op::Disarmed, _) => continue,
        };
        if at >= earlier {
            lines.push(Line::change(Mark::Change, text));
        }
    }
    lines
}

/// Returns each error and suggestion among the lines `shown` that the command printed.
fn failures(shown: &[u8]) -> Vec<Line> {
    let shown = plain(&String::from_utf8_lossy(shown));
    let lines = shown.lines().filter_map(|line| {
        let error = line.strip_prefix("error: ").map(Line::error);
        error.or_else(|| line.strip_prefix("help: ").map(Line::help))
    });
    lines.collect()
}

/// Returns each event of what the makers of the locket of `local` did, in order.
///
/// # Errors
///
/// Returns an error if the database does not respond.
async fn things(local: &Local) -> Result<Vec<Thing>> {
    let things = Topic::<Thing, _>::from(local.database());
    let mut things = things.subscribe(Start::All).await?;
    let events = things.stored().await?.into_iter();
    let events = events.filter_map(|event| event.decode::<Thing>().ok()?.value);
    Ok(events.collect())
}

/// Returns `text` without colour.
pub(crate) fn plain(text: &str) -> String {
    anstream::adapter::strip_str(text).to_string()
}

/// Returns the status of the locket's answer to a request for `url` from the internet, or `None` if
/// it does not answer within [`ANSWERED`].
async fn answer(hosts: &Hosts, url: &Uri) -> Option<StatusCode> {
    let request = http::Request::get(url).body(Bytes::new()).ok()?;
    let answered = tokio::time::timeout(ANSWERED, hosts.fetch(CLIENT.0, request)).await;
    Some(answered.ok()?.ok()?.status())
}

/// The terminal of a command that no person runs: it has no input, and its output is discarded.
struct Nobody;

impl Terminal for Nobody {
    fn out(&self) -> Box<dyn Write + Send> {
        Box::new(io::sink())
    }

    fn err(&self) -> Box<dyn Write + Send> {
        Box::new(io::sink())
    }

    fn line(&self, _prompt: &str, _echo: bool) -> io::Result<Option<Zeroizing<String>>> {
        Ok(None)
    }

    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::default())
    }

    fn is_terminal(&self) -> bool {
        false
    }

    fn attach(&self) -> io::Result<Attached> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn raw(&self) -> io::Result<Box<dyn Any + Send>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
