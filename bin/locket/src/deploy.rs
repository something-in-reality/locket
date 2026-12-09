//! The deploy: from the locket's files to every host running the declaration they state.
//!
//! One function states the declaration, [`manifest::declare`], from the files and what exists; a
//! deploy calls it each time what exists changes:
//!
//! 1. Before anything runs: the files, the release's components, the secrets and the keys. A
//!    refusal here is the manifest's ([`Refusal::Manifest`]): a component with no `source` the
//!    release lacks states nothing.
//! 2. The first declaration, of what exists without a build: each host with the system the
//!    running declaration names, the components of the release, and none built. Signed at the
//!    published serial plus one, the command's kernel runs it without keeping it, so `deploy` and
//!    the providers answer; nothing is handed to anyone.
//! 3. `evaluate`: what nix states of the files. The declaration again, now with each built
//!    component whose WebAssembly a build already made and each secret each host reads, sealed to
//!    it as a setting of its opener ([`Files::opened`]), and each provider's plan, are shown with
//!    the evaluation's notes, every grant and what is to build. `diff` stops here.
//! 4. On consent: each plan is applied, then that declaration is kept, handed to each new host and
//!    published, where it differs from the one running.
//! 5. `build`: what is unbuilt is published and waited for. A failed build ends the deploy, and
//!    no host changes.
//! 6. The declaration of everything built is signed at the next serial and published, where it
//!    differs; then each host is followed until it runs it ([`follow`](crate::follow)).
//!
//! The published serial is the log's newest. A command whose kernel keeps a declaration reads it
//! from the log, and refuses where the log does not answer; one that keeps none is the locket's
//! first deploy, whose declaration is serial 1.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal as _, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use identity::{Credential, Locket, Names, Root, Seed};
use locket::declaration::{Declaration, HostId, LocketId, Signed};
use locket::deploy::Evaluated;
use locket::interface::{BUCKET, DEPLOY, DNS, MACHINE};
use locket::nix::{Derivation, Run, State, StorePath};
use locket::provider::{Bucket, Change, Machine, Outcome, Record};
use locket::{Event as _, Name, native, setting};
use log::{Offset, Put, When};
use manifest::{Built, Stated};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::files::{self, Files};
use crate::follow::{self, QUIET};
use crate::host::{self, Started};
use crate::records::{self, Addressed};
use crate::release::Release;
use crate::render::{self, Line, Mark};
use crate::send::{self, newest};
use crate::{Command, Exit};

/// What a person asked of a deploy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// Shows what would change, and changes nothing.
    pub diff: bool,
    /// Consents to the changes without asking.
    pub yes: bool,
}

/// Why the command refuses, before anything outside the locket changes.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The files state no declaration.
    #[error(transparent)]
    Manifest(manifest::Error),
    /// No host runs a component that exports `locket:deploy/deploy`: the command has no host.
    #[error("no host of `locket.toml` runs a component of the release that exports `{DEPLOY}`")]
    Homeless,
    /// Several hosts run a component that exports `locket:deploy/deploy`.
    #[error("the command's host is one of {}", .0.join(", "))]
    Hosts(Vec<Name>),
    /// A path the command grants is not under its kernel's root.
    #[error("`{}` is not under the kernel's root", .0.display())]
    Outside(PathBuf),
    /// The command's kernel keeps a declaration, and the log does not answer.
    #[error("the log does not answer")]
    Unreachable(#[source] log::Error),
    /// The log holds no declaration and the command's kernel keeps none.
    #[error("no declaration is published")]
    Undeclared,
    /// `deploy` refused to evaluate the files.
    #[error("{0}")]
    Evaluation(String),
    /// A component's `component.toml`, as the files' flake provides it, is refused.
    #[error("`{component}`: {source}")]
    Requirements {
        /// The component.
        component: Name,
        /// The refusal.
        #[source]
        source: manifest::Error,
    },
    /// A resource is stated of a provider that exports no interface of its kind.
    #[error("`{provider}` makes {resource}, and exports no `{interface}`")]
    Unprovided {
        /// The resource.
        resource: String,
        /// The provider, as the files name it.
        provider: String,
        /// The interface it does not export.
        interface: &'static str,
    },
    /// The hosts' modules or the locket's names state DNS records, and no one component exports
    /// `locket:dns/provider`.
    #[error("the locket's records need `{DNS}`, which no one component exports")]
    Unrouted,
    /// A name points at no host with a public address, and at none this deploy makes.
    #[error("`{0}` points at no host with a public address")]
    Unaddressed(String),
    /// The deploy changes something, and standard input is no terminal to ask at.
    #[error("standard input is not a terminal to ask at; pass `--yes` to consent")]
    Unasked,
    /// The person did not consent.
    #[error("deploy cancelled")]
    Cancelled,
    /// Another deploy published a declaration after the one this deploy read.
    #[error("another deploy published a declaration first")]
    Superseded,
    /// A host's system or a component is not built after the build.
    #[error("not built: {}", .0.join(", "))]
    Unbuilt(Vec<String>),
}

/// The files opened, and what the command derives of them before anything runs.
struct Opened {
    files: Files,
    /// The host the command runs on.
    host: Name,
    /// What each component of the release `locket.toml` places states.
    stated: BTreeMap<Name, Stated>,
    sealed: manifest::Sealed,
    /// What exists without a build: the keys, the release's components and the command's
    /// settings.
    built: Built,
}

/// The declaration the hosts run, as the log holds it.
#[derive(Debug, Clone)]
struct Running {
    declaration: Declaration,
    /// Its event's offset; `None` where the log holds none and the kernel keeps it.
    offset: Option<Offset>,
}

impl Command {
    /// Deploys the locket's files: states the declaration, shows what changes, and on consent
    /// makes it so and follows every host to it, writing what a person reads to `out`.
    ///
    /// # Errors
    ///
    /// Returns a [`Refusal`] before anything outside the locket changes, and the errors of the
    /// kernel, the log and `out`.
    pub async fn deploy(self, options: Options, out: &mut (dyn Write + Send)) -> Result<Exit> {
        let Command {
            root,
            directory,
            release,
            machine,
        } = self;
        let opened = open(&root, &directory, &release, &machine)?;
        let mut first = declare(&opened, &opened.stated, &opened.sealed, &opened.built)?;
        let started = start(&root, &opened, machine, &release).await?;
        let locket = opened.files.locket(&root);
        let running = running(&started, &locket.id().into()).await?;
        first.serial = running
            .as_ref()
            .map_or(1, |running| running.declaration.serial + 1);
        let held = running.as_ref().map(|running| &running.declaration);
        if !held.is_some_and(|held| same(held, &first)) {
            started
                .kernel
                .apply(locket.sign(&first))
                .map_err(|error| anyhow!(error))?;
        }
        Deploy {
            root: &root,
            opened: &opened,
            started: &started,
            locket: &locket,
            out,
        }
        .run(options, first, running)
        .await
    }
}

/// A deploy under way.
struct Deploy<'a> {
    root: &'a Seed<Root>,
    opened: &'a Opened,
    started: &'a Started,
    locket: &'a Seed<Locket>,
    out: &'a mut (dyn Write + Send),
}

/// Each provider's plan of its resources of one kind, by the provider.
type Plans<R> = BTreeMap<String, locket::Result<Vec<Change<R>>>>;

impl Deploy<'_> {
    /// Writes `lines` to the output.
    fn show(&mut self, lines: impl IntoIterator<Item = Line>) -> Result<()> {
        for line in lines {
            writeln!(self.out, "{line}")?;
        }
        Ok(())
    }

    /// Runs the deploy from the first declaration, `first`, which the command's kernel runs.
    async fn run(
        mut self,
        options: Options,
        first: Declaration,
        running: Option<Running>,
    ) -> Result<Exit> {
        let started = self.started;
        let kernel = &started.kernel;
        let deploy = first
            .route(native::LOCKET, DEPLOY)
            .ok_or(Refusal::Homeless)?
            .to_owned();
        let evaluated: Evaluated = send::call(kernel, &deploy, DEPLOY, "evaluate", &())
            .await
            .map_err(|error| match error {
                locket::Error::Reject(reason) => anyhow!(Refusal::Evaluation(reason)),
                retry => anyhow!(retry).context("`deploy` does not answer"),
            })?;
        let stated = stated(self.opened, &evaluated)?;
        let mut sealed = self.opened.sealed.clone();
        let files = &self.opened.files;
        sealed.extend(files.opened(self.root, &stated, &evaluated)?);
        let held = running.as_ref().map(|running| &running.declaration);
        let mut runs = BTreeMap::new();
        if running.is_some() {
            runs = Self::runs(started, &derivations(&evaluated)).await?;
        }
        let built = Built {
            serial: first.serial,
            ..existing(self.opened, held_systems(held), &evaluated, &runs)
        };
        let declared = declare(self.opened, &stated, &sealed, &built)?;
        let unbuilt: Vec<(String, Derivation)> = derivations(&evaluated)
            .into_iter()
            .filter(|(_, derivation)| !built_run(&runs, &derivation.path))
            .collect();
        let machines = machines(self.root, &self.opened.files, &evaluated, &declared)?;
        let buckets = buckets(&evaluated, &declared)?;
        let machines = Self::plans(started, MACHINE, machines).await;
        let made: BTreeSet<String> = machines
            .values()
            .filter_map(|plan| plan.as_ref().ok())
            .flatten()
            .filter_map(|change| match change {
                Change::Create(machine) => Some(machine.host.clone()),
                Change::Update { .. } | Change::Delete(_) => None,
            })
            .collect();
        let (mut addresses, unlisted) = Self::listed(started, machines.keys()).await;
        let addressed = records::addressed(&declared, &addresses, &made)?;
        let records = Self::plans(started, DNS, records(&evaluated, &declared, &addressed)?).await;
        let buckets = Self::plans(started, BUCKET, buckets).await;
        let changed = !held.is_some_and(|held| same(held, &declared));
        self.show(evaluated.notes.iter().map(render::note))?;
        self.show(render::changes(held, &declared))?;
        self.show(render::grants(held, &declared))?;
        let mut planned = !addressed.pending.is_empty();
        let mut failed = !unlisted.is_empty();
        for (provider, error) in unlisted {
            self.show([Line::new(Mark::Failed, format!("{provider}: {error}"))])?;
        }
        for (provider, plan) in machines
            .iter()
            .map(|(p, plan)| (p, plan.as_ref().map(|c| render::plan(p, c))))
            .chain(
                records
                    .iter()
                    .map(|(p, plan)| (p, plan.as_ref().map(|c| render::plan(p, c)))),
            )
            .chain(
                buckets
                    .iter()
                    .map(|(p, plan)| (p, plan.as_ref().map(|c| render::plan(p, c)))),
            )
        {
            match plan {
                Ok(lines) => {
                    planned |= lines.iter().any(|line| line.mark != Mark::Same);
                    self.show(lines)?;
                }
                Err(error) => {
                    failed = true;
                    self.show([Line::new(Mark::Failed, format!("{provider}: {error}"))])?;
                }
            }
        }
        if let Some(provider) = records.keys().next() {
            let pending = addressed
                .pending
                .iter()
                .map(|pending| render::pending(provider, pending));
            self.show(pending.collect::<Vec<_>>())?;
        }
        self.show(render::builds(&unbuilt))?;
        if options.diff || failed {
            return Ok(if failed {
                Exit::Failed
            } else {
                Exit::Converged
            });
        }
        if (changed || planned || !unbuilt.is_empty())
            && !options.yes
            && !ask("make these changes?").await?
        {
            return Err(Refusal::Cancelled.into());
        }
        let (made, outcomes) = self.apply(MACHINE, &machines).await?;
        if !made {
            return Ok(Exit::Failed);
        }
        let records = if addressed.pending.is_empty() {
            records
        } else {
            for outcome in outcomes {
                if let Outcome::Made(machine) = outcome {
                    addresses.insert(machine.host, machine.addresses);
                }
            }
            let addressed = records::addressed(&declared, &addresses, &BTreeSet::new())?;
            let records = Self::plans(
                started,
                DNS,
                self::records(&evaluated, &declared, &addressed)?,
            )
            .await;
            for (provider, plan) in &records {
                match plan {
                    Ok(changes) => self.show(render::plan(provider, changes))?,
                    Err(error) => {
                        self.show([Line::new(Mark::Failed, format!("{provider}: {error}"))])?;
                        return Ok(Exit::Failed);
                    }
                }
            }
            records
        };
        if !(self.apply(DNS, &records).await?.0 & self.apply(BUCKET, &buckets).await?.0) {
            return Ok(Exit::Failed);
        }
        let mut unfinished = false;
        let mut current = match running {
            Some(running) if !changed => {
                kernel
                    .apply(self.locket.sign(&running.declaration))
                    .map_err(|error| anyhow!(error))?;
                running
            }
            running => {
                let signed = self.locket.sign(&declared);
                kernel
                    .declare(signed.clone())
                    .map_err(|error| anyhow!(error))?;
                for host in new_hosts(
                    running.as_ref().map(|running| &running.declaration),
                    &declared,
                    self.opened.host.as_str(),
                ) {
                    if let Err(error) = send::declare(kernel, &host, &signed, QUIET).await {
                        unfinished = true;
                        self.show([Line::new(
                            Mark::Failed,
                            format!("{host}: not handed the declaration: {error}"),
                        )])?;
                    }
                }
                let after = running.and_then(|running| running.offset);
                let offset = publish(&started.log, &signed, after).await?;
                Running {
                    declaration: declared,
                    offset: Some(offset),
                }
            }
        };
        if !unbuilt.is_empty() {
            let derivations: Vec<&Derivation> =
                unbuilt.iter().map(|(_, derivation)| derivation).collect();
            let published: locket::Result<()> =
                send::call(kernel, &deploy, DEPLOY, "build", &(derivations,)).await;
            published
                .map_err(|error| anyhow!(error))
                .context("`deploy` did not publish the build")?;
            match self.build(&unbuilt).await? {
                Ok(done) => runs.extend(done),
                Err(exit) => return Ok(exit),
            }
        }
        let systems = built_systems(&evaluated, &runs);
        let built = Built {
            serial: current.declaration.serial + 1,
            ..existing(self.opened, systems, &evaluated, &runs)
        };
        check(&self.opened.files, &evaluated, &built)?;
        let last = declare(self.opened, &stated, &sealed, &built)?;
        if !same(&current.declaration, &last) {
            let signed = self.locket.sign(&last);
            kernel
                .declare(signed.clone())
                .map_err(|error| anyhow!(error))?;
            let offset = publish(&started.log, &signed, current.offset).await?;
            current = Running {
                declaration: last,
                offset: Some(offset),
            };
        }
        let exit = follow::follow(&started.log, &current.declaration, self.out).await?;
        Ok(match exit {
            Exit::Converged if unfinished => Exit::Unfinished,
            exit => exit,
        })
    }

    /// Returns the newest run of each of `derivations` the log holds.
    async fn runs(
        started: &Started,
        derivations: &[(String, Derivation)],
    ) -> Result<BTreeMap<StorePath, Run>> {
        let mut runs = BTreeMap::new();
        for (_, derivation) in derivations {
            let newest = newest::<Run>(&started.log, &derivation.path.0)
                .await
                .map_err(Refusal::Unreachable)?;
            if let Some((_, run)) = newest {
                runs.insert(derivation.path.clone(), run);
            }
        }
        Ok(runs)
    }

    /// Returns each provider's plan of `resources`, by the provider.
    async fn plans<R>(
        started: &Started,
        interface: &str,
        resources: BTreeMap<String, Vec<R>>,
    ) -> Plans<R>
    where
        R: Serialize + DeserializeOwned,
    {
        let mut plans = BTreeMap::new();
        for (provider, resources) in resources {
            let plan =
                send::call(&started.kernel, &provider, interface, "plan", &(resources,)).await;
            plans.insert(provider, plan);
        }
        plans
    }

    /// Returns the addresses of each host whose machine one of `providers` lists, and each
    /// provider whose list failed, with why.
    async fn listed<'p>(
        started: &Started,
        providers: impl Iterator<Item = &'p String>,
    ) -> (BTreeMap<String, Vec<String>>, Vec<(String, locket::Error)>) {
        let mut addresses = BTreeMap::new();
        let mut unlisted = Vec::new();
        for provider in providers {
            let listed: locket::Result<Vec<Machine>> =
                send::call(&started.kernel, provider, MACHINE, "machines", &()).await;
            match listed {
                Ok(machines) => {
                    let held = machines
                        .into_iter()
                        .map(|machine| (machine.host, machine.addresses));
                    addresses.extend(held);
                }
                Err(error) => unlisted.push((provider.clone(), error)),
            }
        }
        (addresses, unlisted)
    }

    /// Has each provider make the changes of its plan, showing the outcome of each; returns
    /// whether each was made, and the outcomes.
    async fn apply<R>(
        &mut self,
        interface: &str,
        plans: &Plans<R>,
    ) -> Result<(bool, Vec<Outcome<R>>)>
    where
        R: Serialize + DeserializeOwned + std::fmt::Display,
    {
        let mut made = true;
        let mut all = Vec::new();
        for (provider, plan) in plans {
            let Ok(changes) = plan else { continue };
            if changes.is_empty() {
                continue;
            }
            let outcomes: locket::Result<Vec<Outcome<R>>> = send::call(
                &self.started.kernel,
                provider,
                interface,
                "apply",
                &(changes,),
            )
            .await;
            match outcomes {
                Ok(outcomes) => {
                    made &= outcomes
                        .iter()
                        .all(|outcome| !matches!(outcome, Outcome::Failed(_)));
                    self.show(
                        outcomes
                            .iter()
                            .map(|outcome| render::outcome(provider, outcome)),
                    )?;
                    all.extend(outcomes);
                }
                Err(error) => {
                    made = false;
                    self.show([Line::new(Mark::Failed, format!("{provider}: {error}"))])?;
                }
            }
        }
        Ok((made, all))
    }

    /// Waits for the runs of `unbuilt`, showing each as it changes: each run built, or the exit
    /// of a build that failed or did not move for [`QUIET`].
    async fn build(
        &mut self,
        unbuilt: &[(String, Derivation)],
    ) -> Result<Result<BTreeMap<StorePath, Run>, Exit>> {
        let mut shown: BTreeMap<StorePath, Line> = BTreeMap::new();
        let mut moved = tokio::time::Instant::now();
        loop {
            let runs = Self::runs(self.started, unbuilt).await?;
            let mut done = 0;
            for (of, derivation) in unbuilt {
                let line = match runs.get(&derivation.path).map(|run| &run.state) {
                    None => Line::new(Mark::Working, format!("build {of}: waiting for a builder")),
                    Some(State::Building { host, built, .. }) => Line::new(
                        Mark::Working,
                        format!("build {of}: on {host}, {built} built"),
                    ),
                    Some(State::Built { .. }) => {
                        done += 1;
                        Line::new(Mark::Done, format!("build {of}: built"))
                    }
                    Some(State::Failed { host, reason }) => {
                        self.show([Line::new(
                            Mark::Failed,
                            format!("build {of}: failed on {host}: {reason}"),
                        )])?;
                        return Ok(Err(Exit::Failed));
                    }
                };
                if shown.get(&derivation.path) != Some(&line) {
                    self.show([line.clone()])?;
                    shown.insert(derivation.path.clone(), line);
                    moved = tokio::time::Instant::now();
                }
            }
            if done == unbuilt.len() {
                return Ok(Ok(runs));
            }
            if moved.elapsed() > QUIET {
                return Ok(Err(Exit::Unfinished));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }
}

/// The command's kernel, started on the declaration it keeps, and the declaration published.
pub(crate) struct Published {
    /// The locket's seed.
    pub(crate) locket: Seed<Locket>,
    /// The kernel.
    pub(crate) started: Started,
    /// The declaration published.
    pub(crate) declaration: Declaration,
}

/// Starts the command's kernel, and returns it with the declaration published.
///
/// # Errors
///
/// Returns [`Refusal::Undeclared`] where the kernel keeps no declaration and the log holds
/// none, [`Refusal::Unreachable`] where the log does not answer, and the errors of the files and
/// the kernel.
pub(crate) async fn published(command: Command) -> Result<Published> {
    let Command {
        root,
        directory,
        release,
        machine,
    } = command;
    let opened = open(&root, &directory, &release, &machine)?;
    let started = start(&root, &opened, machine, &release).await?;
    let locket = opened.files.locket(&root);
    let running = running(&started, &locket.id().into()).await?;
    let running = running.ok_or(Refusal::Undeclared)?;
    Ok(Published {
        locket,
        started,
        declaration: running.declaration,
    })
}

/// Reads the locket's files and the release, and derives what exists without a build.
fn open(
    root: &Seed<Root>,
    directory: &Path,
    release: &Release,
    machine: &host::Machine,
) -> Result<Opened> {
    let files = Files::read(directory)?;
    let mut stated = BTreeMap::new();
    let mut sources = BTreeMap::new();
    for (name, component) in &files.manifest.components {
        if component.source.is_some() {
            continue;
        }
        if let Some(of) = release.stated(name)? {
            stated.insert(name.clone(), of);
            sources.insert(name.clone(), release.object(name)?);
        }
    }
    let host = home(&files, &stated)?;
    let sealed = files.sealed(root)?;
    let locket = files.locket(root);
    let issuer = files
        .manifest
        .issuer
        .as_ref()
        .and_then(|issuer| files.manifest.components.get(issuer).map(|c| (issuer, c)));
    let issuer = issuer.map_or_else(Vec::new, |(issuer, component)| {
        let key = |host: &Name| {
            *locket
                .child(host)
                .component(issuer)
                .endpoint_key()
                .public()
                .as_bytes()
        };
        component.hosts.iter().map(key).collect()
    });
    let root_directory = &machine.directories.root;
    let settings = BTreeMap::from([
        (
            setting::DIRECTORY.to_owned(),
            granted(root_directory, directory)?,
        ),
        (
            setting::IMAGES.to_owned(),
            granted(root_directory, &release.images)?,
        ),
    ]);
    let built = Built {
        serial: 0,
        hosts: files::hosts(root, &files),
        systems: BTreeMap::new(),
        sources,
        issuer,
        settings,
    };
    Ok(Opened {
        files,
        host,
        stated,
        sealed,
        built,
    })
}

/// Returns the host the command runs on: the one host of the components of the release that
/// export `locket:deploy/deploy`. Every other component, a provider among them, is reached on
/// the host the declaration places it on.
fn home(files: &Files, stated: &BTreeMap<Name, Stated>) -> Result<Name, Refusal> {
    let exports = |name: &Name| {
        let stated = stated.get(name);
        stated.is_some_and(|stated| stated.world.exports.iter().any(|export| export == DEPLOY))
    };
    let hosts: BTreeSet<&Name> = files
        .manifest
        .components
        .iter()
        .filter(|(name, _)| exports(name))
        .flat_map(|(_, component)| &component.hosts)
        .collect();
    match hosts.into_iter().collect::<Vec<_>>()[..] {
        [] => Err(Refusal::Homeless),
        [host] => Ok(host.clone()),
        ref several => Err(Refusal::Hosts(
            several.iter().map(|&host| host.clone()).collect(),
        )),
    }
}

/// Returns `path` as a `filesystem` grant names it: absolute, under the kernel's `root`.
fn granted(root: &Path, path: &Path) -> Result<String, Refusal> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Refusal::Outside(path.to_owned()))?;
    Ok(Path::new("/").join(relative).display().to_string())
}

/// Starts the command's kernel on `opened.host`.
async fn start(
    root: &Seed<Root>,
    opened: &Opened,
    machine: host::Machine,
    release: &Release,
) -> Result<Started> {
    let names = Names {
        locket: opened.files.manifest.name.clone(),
        host: opened.host.clone(),
    };
    let relay = opened.files.manifest.relay.clone();
    host::start(
        machine,
        Credential::new(root, names, relay),
        &release.components,
    )
    .await
}

/// Returns the declaration the hosts run: the log's newest where the key whose id is `locket`
/// signed it, or else the one the command's kernel keeps; `None` where it keeps none, for the
/// locket's first deploy.
async fn running(started: &Started, locket: &LocketId) -> Result<Option<Running>, Refusal> {
    let Some(kept) = started.kernel.declaration() else {
        return Ok(None);
    };
    let newest = newest::<Signed>(&started.log, "")
        .await
        .map_err(Refusal::Unreachable)?;
    Ok(Some(match newest {
        Some((event, signed)) => match signed.open(locket) {
            Ok(declaration) => Running {
                declaration,
                offset: Some(event.offset),
            },
            Err(_) => Running {
                declaration: (*kept).clone(),
                offset: Some(event.offset),
            },
        },
        None => Running {
            declaration: (*kept).clone(),
            offset: None,
        },
    }))
}

/// Returns the declaration the files state with what `built` holds of what exists, and the sealed
/// settings `sealed`.
fn declare(
    opened: &Opened,
    stated: &BTreeMap<Name, Stated>,
    sealed: &manifest::Sealed,
    built: &Built,
) -> Result<Declaration, Refusal> {
    manifest::declare(&opened.files.manifest, stated, sealed, built).map_err(Refusal::Manifest)
}

/// Returns what each component states: the release's of its own, and what `evaluated` holds of
/// each built from a flake's input.
fn stated(opened: &Opened, evaluated: &Evaluated) -> Result<BTreeMap<Name, Stated>, Refusal> {
    let mut stated = opened.stated.clone();
    for (name, component) in &evaluated.components {
        if stated.contains_key(name) {
            continue;
        }
        let requirements =
            component
                .requirements
                .parse()
                .map_err(|source| Refusal::Requirements {
                    component: name.clone(),
                    source,
                })?;
        stated.insert(
            name.clone(),
            Stated {
                world: component.world.clone(),
                requirements,
            },
        );
    }
    Ok(stated)
}

/// Returns each derivation `evaluated` holds, by what it is the derivation of.
fn derivations(evaluated: &Evaluated) -> Vec<(String, Derivation)> {
    let systems = evaluated
        .hosts
        .iter()
        .map(|(host, of)| (format!("system of {host}"), of.system.clone()));
    let components = evaluated
        .components
        .iter()
        .filter_map(|(name, of)| Some((format!("component {name}"), of.derivation.clone()?)));
    systems.chain(components).collect()
}

/// Returns whether `runs` holds `path` built.
fn built_run(runs: &BTreeMap<StorePath, Run>, path: &StorePath) -> bool {
    runs.get(path)
        .is_some_and(|run| matches!(run.state, State::Built { .. }))
}

/// Returns what exists: what `opened` derives, the system each host runs of `systems`, and each
/// component `runs` holds built.
fn existing(
    opened: &Opened,
    systems: BTreeMap<Name, StorePath>,
    evaluated: &Evaluated,
    runs: &BTreeMap<StorePath, Run>,
) -> Built {
    let mut built = Built {
        systems,
        ..opened.built.clone()
    };
    for (name, of) in &evaluated.components {
        let run = of
            .derivation
            .as_ref()
            .and_then(|derivation| runs.get(&derivation.path));
        if let Some(Run {
            state:
                State::Built {
                    component: Some(object),
                    ..
                },
            ..
        }) = run
        {
            built.sources.insert(name.clone(), *object);
        }
    }
    built
}

/// Returns the system the declaration `held` names of each host.
fn held_systems(held: Option<&Declaration>) -> BTreeMap<Name, StorePath> {
    let hosts = held.into_iter().flat_map(|held| &held.hosts);
    hosts
        .filter_map(|(name, host)| Some((name.clone(), host.system.clone()?)))
        .collect()
}

/// Returns the system of each host `evaluated` holds that `runs` holds built: its derivation's
/// first output.
fn built_systems(
    evaluated: &Evaluated,
    runs: &BTreeMap<StorePath, Run>,
) -> BTreeMap<Name, StorePath> {
    let output = |path: &StorePath| match &runs.get(path)?.state {
        State::Built { outputs, .. } => outputs.first().cloned(),
        _ => None,
    };
    let systems = evaluated
        .hosts
        .iter()
        .filter_map(|(host, of)| Some((host.clone(), output(&of.system.path)?)));
    systems.collect()
}

/// Checks that `built` holds a system for each host with modules and each component of the
/// files: every system and source is built.
fn check(files: &Files, evaluated: &Evaluated, built: &Built) -> Result<(), Refusal> {
    let systems = evaluated
        .hosts
        .keys()
        .filter(|host| !built.systems.contains_key(*host))
        .map(|host| format!("system of {host}"));
    let sources = files
        .manifest
        .components
        .keys()
        .filter(|name| !built.sources.contains_key(*name))
        .map(|name| format!("component {name}"));
    let unbuilt: Vec<String> = systems.chain(sources).collect();
    if unbuilt.is_empty() {
        Ok(())
    } else {
        Err(Refusal::Unbuilt(unbuilt))
    }
}

/// Returns whether `a` and `b` state the same, whatever their serials.
fn same(a: &Declaration, b: &Declaration) -> bool {
    Declaration {
        serial: b.serial,
        ..a.clone()
    } == *b
}

/// Returns the hosts of `declaration` that `running` lacks, or lists with another key, but
/// `home`: those the declaration is handed to.
fn new_hosts(running: Option<&Declaration>, declaration: &Declaration, home: &str) -> Vec<Name> {
    let known = |name: &Name, id: HostId| {
        running
            .and_then(|running| running.hosts.get(name))
            .is_some_and(|held| held.id == id)
    };
    let new = declaration
        .hosts
        .iter()
        .filter(|(name, host)| *name != home && !known(name, host.id));
    new.map(|(name, _)| name.clone()).collect()
}

/// Returns each machine the declaration states, by the provider that makes it, and each
/// component that exports `locket:machine/provider` with none: made from the image of its
/// platform, with its host's credential, on the locket's relay, and the ports its modules admit.
fn machines(
    root: &Seed<Root>,
    files: &Files,
    evaluated: &Evaluated,
    declaration: &Declaration,
) -> Result<BTreeMap<String, Vec<Machine>>, Refusal> {
    let mut machines: BTreeMap<String, Vec<Machine>> = declaration
        .exporters(MACHINE)
        .into_iter()
        .map(|provider| (provider.to_owned(), Vec::new()))
        .collect();
    for (name, host) in &files.manifest.hosts {
        let Some(machine) = &host.machine else {
            continue;
        };
        let Some(made) = machines.get_mut(machine.provider.as_str()) else {
            return Err(Refusal::Unprovided {
                resource: format!("the machine of `{name}`"),
                provider: machine.provider.to_string(),
                interface: MACHINE,
            });
        };
        let names = Names {
            locket: files.manifest.name.clone(),
            host: name.clone(),
        };
        let ports = evaluated
            .hosts
            .get(name)
            .map(|of| of.requirements.ports.clone())
            .unwrap_or_default();
        made.push(Machine {
            host: name.to_string(),
            platform: host.platform,
            settings: machine.settings.clone(),
            image: Release::image(host.platform),
            credential: Credential::new(root, names, files.manifest.relay.clone())
                .to_bytes()
                .to_vec(),
            addresses: Vec::new(),
            ports,
        });
    }
    Ok(machines)
}

/// Returns the records the hosts' modules state and the address records `addressed` holds, by the
/// one component that exports `locket:dns/provider` to the command; none where there are none and
/// none exports it.
///
/// # Errors
///
/// Returns [`Refusal::Unrouted`] where there are records, or names that wait for a host, and no
/// one component exports `locket:dns/provider`.
fn records(
    evaluated: &Evaluated,
    declaration: &Declaration,
    addressed: &Addressed,
) -> Result<BTreeMap<String, Vec<Record>>, Refusal> {
    let stated = evaluated
        .hosts
        .values()
        .flat_map(|of| of.requirements.records.iter());
    let records: BTreeSet<Record> = stated.chain(&addressed.records).cloned().collect();
    match declaration.route(native::LOCKET, DNS) {
        Some(provider) => Ok(BTreeMap::from([(
            provider.to_owned(),
            records.into_iter().collect(),
        )])),
        None if records.is_empty() && addressed.pending.is_empty() => Ok(BTreeMap::new()),
        None => Err(Refusal::Unrouted),
    }
}

/// Returns the buckets the hosts' modules state, by the provider that makes each, and each
/// component that exports `locket:bucket/provider` with none.
fn buckets(
    evaluated: &Evaluated,
    declaration: &Declaration,
) -> Result<BTreeMap<String, Vec<Bucket>>, Refusal> {
    let mut buckets: BTreeMap<String, Vec<Bucket>> = declaration
        .exporters(BUCKET)
        .into_iter()
        .map(|provider| (provider.to_owned(), Vec::new()))
        .collect();
    for of in evaluated.hosts.values() {
        for (provider, stated) in &of.requirements.buckets {
            let Some(made) = buckets.get_mut(provider) else {
                let names: Vec<&str> = stated.iter().map(|bucket| bucket.name.as_str()).collect();
                return Err(Refusal::Unprovided {
                    resource: format!("the buckets {}", names.join(", ")),
                    provider: provider.clone(),
                    interface: BUCKET,
                });
            };
            made.extend(stated.iter().cloned());
        }
    }
    Ok(buckets)
}

/// Appends `signed` to `locket:declaration@1`, conditional on its newest event being at
/// `after`, or there being none; trying again while the log does not answer, until [`QUIET`]
/// has passed. Returns the event's offset.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] where another declaration was published after `after`, and the
/// log's error.
async fn publish(log: &log::Log, signed: &Signed, after: Option<Offset>) -> Result<Offset> {
    let put = Put {
        topic: Signed::TOPIC,
        key: String::new(),
        value: Some(locket::encode(signed)),
        when: Some(after.map_or(When::Absent, When::At)),
    };
    let deadline = tokio::time::Instant::now() + QUIET;
    loop {
        match log.append(native::LOCKET, vec![put.clone()]).await {
            Ok(offsets) => return Ok(offsets.start),
            Err(log::Error::Conflict { .. }) => return Err(Refusal::Superseded.into()),
            Err(error) if error.is_transient() && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            Err(error) => return Err(anyhow!(error).context("failed to publish the declaration")),
        }
    }
}

/// Asks `question` at the terminal, and returns whether the answer is `y` or `yes`.
///
/// # Errors
///
/// Returns [`Refusal::Unasked`] where standard input is no terminal, and the error of reading
/// it.
async fn ask(question: &'static str) -> Result<bool> {
    let read = tokio::task::spawn_blocking(move || -> Result<bool> {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            return Err(Refusal::Unasked.into());
        }
        anstream::eprint!("{question} [y/N] ");
        let mut answer = String::new();
        stdin
            .read_line(&mut answer)
            .context("failed to read the answer")?;
        Ok(matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    });
    read.await?
}

#[cfg(test)]
mod tests {
    use locket::declaration::{Host, Platform};
    use locket::deploy;
    use locket::provider::Ports;

    use super::*;

    const LOCKET: &str = r#"
        name = "home"
        stores = ["exeter"]
        relay = "https://relay.example.org"

        [hosts.exeter]
        platform = "x86_64-linux"
        modules = ["base"]

        [hosts.dev]
        platform = "aarch64-linux"
        machine = { hypervisor = {} }
    "#;

    fn files() -> Files {
        let manifest = LOCKET
            .parse::<manifest::Manifest>()
            .expect("the locket's file");
        Files {
            directory: PathBuf::from("/locket"),
            manifest,
        }
    }

    fn host(id: u8) -> Host {
        Host {
            id: iroh_base::SecretKey::from_bytes(&[id; 32]).public().into(),
            platform: Platform::X86_64Linux,
            system: None,
            machine: None,
        }
    }

    fn declaration(hosts: &[(&str, u8)]) -> Declaration {
        Declaration {
            locket: Name::from_static("home"),
            serial: 1,
            hosts: hosts
                .iter()
                .map(|&(name, id)| (name.parse().expect("a name"), host(id)))
                .collect(),
            stores: vec![Name::from_static("exeter")],
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
            issuer: None,
        }
    }

    fn evaluated() -> Evaluated {
        let system = Derivation {
            path: StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system.drv".into()),
            platform: Platform::X86_64Linux,
        };
        let requirements = deploy::Requirements {
            ports: Ports {
                tcp: vec![22],
                udp: Vec::new(),
            },
            ..Default::default()
        };
        let exeter = deploy::Host {
            system,
            requirements,
        };
        Evaluated {
            hosts: BTreeMap::from([(Name::from_static("exeter"), exeter)]),
            ..Evaluated::default()
        }
    }

    // The declaration is handed to each host the running one lacks or lists with another key,
    // and never to the command's own; to every other host on a locket's first deploy.
    #[test]
    fn a_declaration_is_handed_to_each_new_host() {
        let running = declaration(&[("laptop", 1), ("exeter", 2), ("york", 3)]);
        let next = declaration(&[("laptop", 1), ("exeter", 2), ("york", 4), ("wells", 5)]);
        assert_eq!(
            new_hosts(Some(&running), &next, "laptop"),
            ["wells", "york"]
        );
        assert_eq!(
            new_hosts(None, &next, "laptop"),
            ["exeter", "wells", "york"]
        );
    }

    // A machine is made from the image of its platform, with its host's credential on the
    // locket's relay and the ports its modules admit, by the provider `locket.toml` names; a
    // provider that exports no machines refuses before anything changes.
    #[test]
    fn a_machine_carries_its_host_s_credential_and_a_missing_provider_is_refused() {
        let root = Seed::<Root>::generate();
        let mut declared = declaration(&[]);
        let refused = machines(&root, &files(), &evaluated(), &declared);
        assert!(
            matches!(
                refused,
                Err(Refusal::Unprovided {
                    interface: MACHINE,
                    ..
                })
            ),
            "{refused:?}"
        );
        let mut hypervisor = manifest_component();
        hypervisor.world.exports.push(MACHINE.into());
        declared
            .components
            .insert(Name::from_static("hypervisor"), hypervisor);
        let machines = machines(&root, &files(), &evaluated(), &declared).expect("the machines");
        let dev = &machines["hypervisor"][0];
        assert_eq!(
            (dev.host.as_str(), dev.image.as_str()),
            ("dev", "aarch64-linux.raw.zst")
        );
        let names = Names {
            locket: "home".parse().expect("a name"),
            host: "dev".parse().expect("a name"),
        };
        let relay = "https://relay.example.org".parse().expect("a relay's URL");
        assert_eq!(
            dev.credential,
            Credential::new(&root, names, Some(relay))
                .to_bytes()
                .to_vec()
        );
    }

    fn manifest_component() -> locket::declaration::Component {
        locket::declaration::Component {
            source: locket::declaration::Source::Native,
            world: locket::declaration::World::default(),
            hosts: Vec::new(),
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: locket::declaration::Grants::default(),
            memory: 0,
        }
    }

    // A deploy declares a second time only once every system and component is built.
    #[test]
    fn a_declaration_with_a_system_not_built_is_refused() {
        let built = Built {
            serial: 2,
            hosts: BTreeMap::new(),
            systems: BTreeMap::new(),
            sources: BTreeMap::new(),
            issuer: Vec::new(),
            settings: BTreeMap::new(),
        };
        let refused = check(&files(), &evaluated(), &built);
        assert!(
            matches!(&refused, Err(Refusal::Unbuilt(unbuilt)) if unbuilt == &["system of exeter"]),
            "{refused:?}"
        );
        let system = StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system".into());
        let built = Built {
            systems: BTreeMap::from([(Name::from_static("exeter"), system)]),
            ..built
        };
        assert!(check(&files(), &evaluated(), &built).is_ok());
    }

    // Two declarations are the same where they state the same, whatever their serials.
    #[test]
    fn serials_do_not_make_declarations_differ() {
        let first = declaration(&[("exeter", 2)]);
        let next = Declaration {
            serial: 7,
            ..first.clone()
        };
        assert!(same(&first, &next));
        assert!(!same(&first, &declaration(&[("exeter", 3)])));
    }

    // A path the command grants is absolute under its kernel's root.
    #[test]
    fn a_granted_path_is_under_the_kernel_s_root() {
        assert_eq!(
            granted(Path::new("/"), Path::new("/home/dyl/locket")).expect("under"),
            "/home/dyl/locket"
        );
        assert_eq!(
            granted(Path::new("/tmp/root"), Path::new("/tmp/root/locket")).expect("under"),
            "/locket"
        );
        assert!(matches!(
            granted(Path::new("/tmp/root"), Path::new("/locket")),
            Err(Refusal::Outside(_))
        ));
    }
}
