//! [`plan`], [`image`] and [`apply`]: each driver's plan of the machines of its kind, the image
//! a machine it creates or replaces boots, and its changes made; and [`Changed`], the machines
//! a run changed, whose consoles show why one does not answer.
//!
//! A machine a driver creates boots the base image of its host's platform, stamped with the
//! host's credential ([`provider::Boot`]), and converges from the log: its daemon joins, and its
//! builder builds its system once the newest `Declaration` names it a builder. This machine
//! fetches each image locket publishes into nix's store and decompresses it, all at once, while
//! the run deletes machines and applies the providers' plans.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use build::Evaluate;
use declaration::Locket;
use futures_util::future::join_all;
use identity::{Name, Root, Seed};
use nix::Daemon;
use provider::{Action, Boot, Change, Driver, Image, Machines, Required, Stage};

use crate::provide;
use crate::render::{self, Line, Live, Table};

/// Returns the image `change` of `host`'s machine boots where it creates or replaces one: the
/// base image of its platform as `evaluate` evaluates it for `locket`, fetched into nix's store
/// and held there by a connection of its own to nix's daemon at `nix` while it decompresses into
/// `dir`. A bar in `live`'s `table` shows it while it fetches and decompresses.
///
/// # Errors
///
/// A host outside `locket`, and the image failing to evaluate, fetch or decompress, naming its
/// host.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn image(
    evaluate: &dyn Evaluate,
    locket: &Locket,
    nix: &Path,
    dir: &Path,
    name: &Name,
    change: &Change,
    live: &Live,
    table: Table,
) -> Result<Option<Image>> {
    if !boots(change) {
        return Ok(None);
    }
    let host = locket.host(name)?;
    let mut bar = live.bar(table, &change.object.as_str().into(), "fetching its image");
    let failed = |action| format!("failed to {action} the image of host `{name}`");
    let compressed = evaluate.base_image(host).await;
    let compressed = compressed.with_context(|| failed("fetch"))?;
    let mut daemon = Daemon::connect(nix)
        .await
        .context("failed to connect to nix's daemon")?;
    let held = daemon.add_temp_root(&compressed).await;
    held.with_context(|| failed("fetch"))?;
    bar.phase("decompressing its image");
    let (system, path) = (host.system(), dir.join(name.as_str()));
    let image = tokio::task::spawn_blocking(move || {
        Image::decompress(PathBuf::from(&compressed), system, path)
    });
    let image = image.await.expect("decompressing an image does not panic");
    Ok(Some(image.with_context(|| failed("decompress"))?))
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

    /// Returns why `host`'s machine is skipped: its driver could not read it.
    #[must_use]
    pub fn unavailable(&self, host: &Name) -> Option<&Arc<provider::Error>> {
        let plans = self.plans.iter().filter_map(|(_, plan)| plan.as_ref().ok());
        plans
            .into_iter()
            .find_map(|plan| plan.unavailable.get(host))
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

/// Has `driver` make `change` of `host`'s machine, booting `image` with its credential of
/// `locket` under `root` where it creates or replaces one. A bar in `live`'s `table` shows each
/// stage the driver enters and the bytes it sends while it runs; returns the outcome's line.
///
/// # Errors
///
/// Its credential failing to derive, and the driver failing to read the machine again.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply(
    driver: &dyn Driver,
    required: &Required,
    host: &Name,
    change: &Change,
    image: Option<Image>,
    locket: &Locket,
    root: &Seed<Root>,
    live: &Live,
    table: Table,
) -> Result<Line> {
    let credential = match image {
        Some(_) => Some(locket.credential(root, locket.host(host)?)?),
        None => None,
    };
    let boot = image.as_ref().zip(credential.as_ref());
    let boot = boot.map(|(image, credential)| Boot { image, credential });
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
    Ok(provide::outcome_line(change, &outcome))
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
