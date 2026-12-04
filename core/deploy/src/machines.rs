//! [`plan`], [`images`] and [`apply`]: each driver's plan of the machines of its kind, the images
//! the machines it creates or replaces boot, and its changes made.
//!
//! A new NixOS host boots the base image of its platform and converges from it, unless it must
//! run before another builds for it: the first store host, or a host no other builds for
//! ([`build::boots_own_image`]), which boots its own system's image. This machine builds each
//! image through nix's daemon before anything changes, and the host's driver boots it with the
//! host's credential ([`provider::Boot`]).

use std::collections::BTreeMap;

use anyhow::{Context as _, Result};
use build::Evaluate;
use declaration::Locket;
use futures_util::future::join_all;
use identity::{Name, Root, Seed};
use nix::{Daemon, Platform};
use provider::{Action, Boot, Change, Driver, Image, Machines, Required};
use tempfile::TempDir;

use crate::evaluate::Declared;
use crate::provide;
use crate::render::{Help, Mark, Table};

/// The images of the hosts a run creates, each held in nix's store by an out-link in a directory
/// of its own, which dropping the value removes.
#[derive(Debug)]
pub struct Images {
    _dir: TempDir,
    images: BTreeMap<Name, Image>,
}

impl Images {
    /// Returns the image of `host`, once built.
    #[must_use]
    pub fn get(&self, host: &Name) -> Option<&Image> {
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

/// Builds the image each of `hosts` boots, of `declared`, evaluated by `evaluate`, through nix's
/// `daemon`.
///
/// # Errors
///
/// A host outside `locket`, and an image failing to evaluate or to build, naming its host.
pub async fn images(
    declared: &Declared,
    evaluate: &dyn Evaluate,
    locket: &Locket,
    hosts: &[Name],
    daemon: &mut Daemon,
) -> Result<Images> {
    let dir = tempfile::tempdir().context("failed to create a directory for the images")?;
    let systems = (declared.hosts.iter())
        .map(|(name, host)| (name.clone(), host.configuration.clone()))
        .collect();
    let mut images = BTreeMap::new();
    for name in hosts {
        let host = locket.host(name)?;
        let derivation = match build::boots_own_image(locket, host, &systems) {
            true => evaluate.image(host).await,
            false => evaluate.base_image(host).await,
        };
        let failed = || failed(name, host.system());
        let derivation = derivation.with_context(failed)?;
        let link = dir.path().join(name.as_str());
        let built = derivation.build(daemon, &link, |_| {}).await;
        let built = built.with_context(failed)?;
        let image = Image {
            path: built.disk(),
            system: host.system(),
            esp: built.esp(),
        };
        images.insert(name.clone(), image);
    }
    Ok(Images { _dir: dir, images })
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

    /// Returns the hosts whose machines are created or replaced, which boot an image.
    #[must_use]
    pub fn booted(&self) -> Vec<Name> {
        let changes = self.changes();
        let booted = changes.filter(|(_, _, change)| boots(change));
        booted.map(|(_, host, _)| host.clone()).collect()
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
/// credential of `locket` under `root` where it creates or replaces one, and prints the outcome in
/// `table`; returns its mark.
///
/// # Errors
///
/// A created host without its image, its credential failing to derive, and the driver failing
/// to read the machine again.
#[allow(clippy::too_many_arguments)]
pub async fn apply(
    driver: &dyn Driver,
    required: &Required,
    host: &Name,
    change: &Change,
    images: &Images,
    locket: &Locket,
    root: &Seed<Root>,
    table: &Table,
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
    let outcome = driver.apply(required, host, change, boot).await;
    let outcome = outcome.with_context(|| format!("failed to change the machine of `{host}`"))?;
    let line = provide::outcome_line(change, &outcome);
    anstream::println!("{}", table.line(&line));
    Ok(line.mark)
}
