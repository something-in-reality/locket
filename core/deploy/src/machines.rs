//! [`plan`], [`images`] and [`apply`]: each driver's plan of the machines of its kind, the images
//! the machines it creates or replaces boot, and its changes made; and [`Changed`], the machines
//! a run changed, whose consoles show why one does not answer.
//!
//! A machine a driver creates boots the base image of its host's platform, stamped with the
//! host's credential ([`provider::Boot`]), and converges from the log: its daemon joins, and its
//! builder builds its system once the newest `Declaration` names it a builder. The first store
//! host of a locket whose log holds no `Declaration` boots its own system's image instead: no log
//! answers before it, nor the relay its edge serves, so nothing could reach it to converge. This
//! machine builds each image through nix's daemon before anything changes.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result};
use build::Evaluate;
use declaration::Locket;
use futures_util::future::join_all;
use identity::{Name, Root, Seed};
use nix::{Building, Daemon, Platform};
use provider::{Action, Boot, Change, Driver, Image, Machines, Required, Stage};
use tempfile::TempDir;

use crate::plan::Against;
use crate::provide;
use crate::render::{self, Help, Live, Mark, Table};

/// The images of the hosts a run creates, each held in nix's store by an out-link in a directory
/// of its own, which dropping the value removes.
#[derive(Debug)]
pub(crate) struct Images {
    _dir: TempDir,
    images: BTreeMap<Name, Image>,
}

impl Images {
    /// Returns the image of `host`, once built.
    #[must_use]
    pub(crate) fn get(&self, host: &Name) -> Option<&Image> {
        self.images.get(host)
    }

    /// Returns `images`, as built elsewhere.
    #[cfg(test)]
    pub(crate) fn of(images: BTreeMap<Name, Image>) -> Images {
        let dir = tempfile::tempdir().expect("a directory");
        Images { _dir: dir, images }
    }
}

/// Returns the refusal of an image of `host` on `platform` that failed to build: one of another
/// kernel than this machine's names the builder that builds it.
fn failed(host: &Name, platform: Platform) -> anyhow::Error {
    let message = format!("failed to build the image of host `{host}`");
    if platform.is_darwin() == Platform::CURRENT.is_darwin() {
        return anyhow::anyhow!(message);
    }
    let help = format!(
        "this machine builds `{platform}` through a builder: set `nix.linux-builder.enable` on a Mac"
    );
    Help::new(message, help).into()
}

/// Builds the image each machine `driven` creates or replaces boots, of `locket` as `evaluate`
/// evaluates it, through nix's `daemon`: the base image of its platform, or, for the first store
/// host while `against` holds no `Declaration`, its own. Each shows a bar in `live`'s `table`
/// while it evaluates and builds.
///
/// # Errors
///
/// A host outside `locket`, and an image failing to evaluate or to build, naming its host.
pub(crate) async fn images(
    evaluate: &dyn Evaluate,
    locket: &Locket,
    driven: &Driven<'_>,
    against: &Against,
    daemon: &mut Daemon,
    live: &Live,
    table: Table,
) -> Result<Images> {
    let dir = tempfile::tempdir().context("failed to create a directory for the images")?;
    let own = boots_own(locket, against);
    let mut images = BTreeMap::new();
    for (_, name, change) in driven.changes().filter(|(_, _, change)| boots(change)) {
        let host = locket.host(name)?;
        let mut bar = live.bar(
            table,
            &change.object.as_str().into(),
            "evaluating its image",
        );
        let (derivation, phase) = match own == Some(name) {
            true => (evaluate.image(host).await, "building its own image"),
            false => (evaluate.base_image(host).await, "building the base image"),
        };
        let failed = || failed(name, host.system());
        let derivation = derivation.with_context(failed)?;
        bar.phase(phase);
        let link = dir.path().join(name.as_str());
        let mut shown = Shown::default();
        let built = derivation.build(daemon, &link, |building| bar.step(&shown.with(building)));
        let built = built.await.with_context(failed)?;
        let image = Image {
            path: built.disk(),
            system: host.system(),
            esp: built.esp(),
        };
        images.insert(name.clone(), image);
    }
    Ok(Images { _dir: dir, images })
}

/// Returns the host of `locket` that boots its own system's image: its first store host, while
/// `against` holds no `Declaration`.
pub(crate) fn boots_own<'l>(locket: &'l Locket, against: &Against) -> Option<&'l Name> {
    locket
        .store()
        .first()
        .filter(|_| against.newest().is_none())
}

/// What an image's bar shows of its build: the derivations built of those to build, and the
/// newest line of a build's log.
#[derive(Default)]
struct Shown {
    built: Option<(u64, u64)>,
    line: Option<String>,
}

impl Shown {
    /// Takes `building` in and returns the step it shows, as `3 / 12 · <line>`.
    fn with(&mut self, building: Building) -> String {
        match building {
            Building::Progress(builds) => self.built = Some((builds.done, builds.expected)),
            Building::Line(line) => self.line = Some(crate::follow::stored(&line)),
        }
        let built = (self.built).map(|(done, expected)| format!("{done} / {expected}"));
        let shown: Vec<&str> = [built.as_deref(), self.line.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        shown.join(" · ")
    }
}

/// Each linked driver with its plan of the machines of its kind, or why it failed to plan.
pub struct Driven<'a> {
    /// The drivers and their plans, in the order they are linked.
    pub plans: Vec<(&'a dyn Driver, Result<Machines>)>,
}

impl Driven<'_> {
    /// Returns whether a driver's machines meet `requirement` as they are made.
    #[must_use]
    pub fn satisfies(&self, requirement: &provider::Requirement) -> bool {
        let plans = self.plans.iter().filter_map(|(_, plan)| plan.as_ref().ok());
        plans
            .into_iter()
            .any(|plan| plan.satisfies.contains(requirement))
    }
}

impl std::fmt::Debug for Driven<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let plans = (self.plans.iter()).map(|(driver, plan)| (driver.kind(), plan));
        f.debug_map().entries(plans).finish()
    }
}

impl<'a> Driven<'a> {
    /// Returns each planned change with its driver and its host, in the drivers' order.
    pub fn changes(&self) -> impl Iterator<Item = (&'a dyn Driver, &Name, &Change)> {
        let plans = self.plans.iter();
        let plans = plans.filter_map(|(driver, plan)| Some((*driver, plan.as_ref().ok()?)));
        plans.flat_map(|(driver, plan)| {
            (plan.changes.iter()).map(move |(host, change)| (driver, host, change))
        })
    }

    /// Returns the change planned of `host`'s machine.
    #[must_use]
    pub fn change(&self, host: &Name) -> Option<&Change> {
        let mut changes = self.changes();
        changes.find_map(|(_, planned, change)| (planned == host).then_some(change))
    }

    /// Returns every driver's notes.
    pub fn notes(&self) -> impl Iterator<Item = &String> {
        let plans = self.plans.iter().filter_map(|(_, plan)| plan.as_ref().ok());
        plans.flat_map(|plan| &plan.notes)
    }

    /// Returns the machines the plans create, update or replace, of the hosts of `required`.
    #[must_use]
    pub fn changed<'r>(&self, required: &'r Required) -> Changed<'r>
    where
        'a: 'r,
    {
        let changes = self.changes();
        let changes = changes.filter(|(_, _, change)| change.action != Action::Delete);
        let changed =
            changes.filter_map(|(driver, host, _)| Some((driver, required.hosts.get(host)?)));
        changed.collect()
    }
}

/// Returns whether `change` makes a machine, which boots an image.
fn boots(change: &Change) -> bool {
    matches!(change.action, Action::Create | Action::Replace)
}

/// Plans each of `drivers` against `required`, at once.
pub async fn plan<'a>(drivers: &[&'a dyn Driver], required: &Required) -> Driven<'a> {
    let plans = drivers.iter().map(|driver| async move {
        let plan = driver.plan(required).await.map_err(|error| {
            let kind = driver.kind();
            anyhow::Error::from(error).context(format!("failed to plan the machines `{kind}`"))
        });
        (*driver, plan)
    });
    Driven {
        plans: join_all(plans).await,
    }
}

/// Has `driver` make `change` of `host`'s machine, booting its image of `images` with its
/// credential of `locket` under `root` where it creates or replaces one. A bar in `live`'s
/// `table` shows each stage the driver enters and the bytes it sends, and settles into the
/// outcome; returns its mark.
///
/// # Errors
///
/// A created host without its image, its credential failing to derive, and the driver failing
/// to read the machine again.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply(
    driver: &dyn Driver,
    required: &Required,
    host: &Name,
    change: &Change,
    images: &Images,
    locket: &Locket,
    root: &Seed<Root>,
    live: &Live,
    table: Table,
) -> Result<Mark> {
    let credential = match boots(change) {
        true => Some(locket.credential(root, locket.host(host)?)?),
        false => None,
    };
    let boot = match &credential {
        Some(credential) => Some(Boot {
            image: images
                .get(host)
                .with_context(|| format!("missing image of host `{host}`"))?,
            credential,
        }),
        None => None,
    };
    let phase = match change.action {
        Action::Create => "creating",
        Action::Update => "updating",
        Action::Replace => "replacing",
        Action::Delete => "deleting",
    };
    let mut bar = live.bar(table, &change.object.as_str().into(), phase);
    let mut report = |stage| match stage {
        Stage::Enters(phase) => bar.phase(&phase),
        Stage::Sent { sent, total } => bar.step(&render::bytes(sent, total)),
    };
    let outcome = driver
        .apply(required, host, change, boot, &mut report)
        .await;
    let outcome = outcome.with_context(|| format!("failed to change the machine of `{host}`"))?;
    let line = provide::outcome_line(change, &outcome);
    bar.finish(&line);
    Ok(line.mark)
}

/// The hosts whose machines a run creates, updates or replaces, each with its driver: those that
/// may not answer while their machines start, and whose consoles show why one never does.
#[derive(Default)]
pub struct Changed<'a>(BTreeMap<Name, (&'a dyn Driver, &'a provider::Host)>);

impl std::fmt::Debug for Changed<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl<'a> FromIterator<(&'a dyn Driver, &'a provider::Host)> for Changed<'a> {
    fn from_iter<I: IntoIterator<Item = (&'a dyn Driver, &'a provider::Host)>>(iter: I) -> Self {
        let hosts = iter.into_iter();
        Changed(
            hosts
                .map(|(driver, host)| (host.name.clone(), (driver, host)))
                .collect(),
        )
    }
}

impl Changed<'_> {
    /// Returns whether the run changed `host`'s machine.
    #[must_use]
    pub fn contains(&self, host: &Name) -> bool {
        self.0.contains_key(host)
    }

    /// Returns the console of each of `hosts` the run changed, by host, each read at once: its
    /// newest output, or why its driver failed to read it.
    pub async fn consoles<'h>(
        &self,
        hosts: impl IntoIterator<Item = &'h Name>,
    ) -> Vec<(Name, provider::Result<String>)> {
        let changed = hosts.into_iter().filter_map(|host| self.0.get(host));
        let read = changed
            .map(|(driver, host)| async move { (host.name.clone(), driver.console(host).await) });
        join_all(read).await
    }

    /// Prints on standard error the tail of the console of each of `hosts` the run changed, or
    /// a warning where its driver failed to read it.
    pub async fn print_consoles<'h>(&self, hosts: impl IntoIterator<Item = &'h Name>) {
        for (host, console) in self.consoles(hosts).await {
            match console {
                Ok(console) => anstream::eprint!("{}", render::console(&host, &console)),
                Err(error) => {
                    let error = anyhow::Error::from(error)
                        .context(format!("failed to read the console of `{host}`"));
                    anstream::eprintln!("warning: {error:?}");
                }
            }
        }
    }
}
