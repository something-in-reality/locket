//! [`images`] and [`machines`]: the machines a host lacks, made by its driver from the image it
//! boots and its credential.
//!
//! A new NixOS host boots the base image of its platform and converges from it, unless it must
//! run before another builds for it: the first store host, or a host no other builds for
//! ([`build::boots_own_image`]), which boots its own system's image. This machine builds each
//! image through nix's daemon before anything changes, and the host's driver copies it with the
//! host's credential ([`provider::Driver::create`]).

use std::collections::BTreeMap;

use anyhow::{Context as _, Result};
use build::Evaluate;
use declaration::Locket;
use identity::{Name, Root, Seed};
use nix::{Daemon, Platform};
use provider::{Driver, Image};
use tempfile::TempDir;

use crate::evaluate::Declared;
use crate::render::{self, Help, Line, Mark};

/// The images of the hosts a run creates, each held in nix's store by an out-link in a directory
/// of its own, which dropping the value removes.
#[derive(Debug)]
pub struct Images {
    dir: TempDir,
    images: BTreeMap<Name, Image>,
}

impl Images {
    /// Returns the image of `host`, once built.
    #[must_use]
    pub fn get(&self, host: &Name) -> Option<&Image> {
        self.images.get(host)
    }

    /// Builds the image of each of `hosts` not yet built, as [`images`] does.
    ///
    /// # Errors
    ///
    /// As [`images`].
    pub async fn extend(
        &mut self,
        declared: &Declared,
        evaluate: &dyn Evaluate,
        locket: &Locket,
        hosts: &[Name],
        daemon: &mut Daemon,
    ) -> Result<()> {
        for name in hosts {
            if self.images.contains_key(name) {
                continue;
            }
            let host = locket.host(name)?;
            let systems = (declared.hosts.iter())
                .map(|(name, host)| (name.clone(), host.configuration.clone()))
                .collect();
            let derivation = match build::boots_own_image(locket, host, &systems) {
                true => evaluate.image(host).await,
                false => evaluate.base_image(host).await,
            };
            let failed = || failed(name, host.system());
            let derivation = derivation.with_context(failed)?;
            let link = self.dir.path().join(name.as_str());
            let built = derivation.build(daemon, &link, |_| {}).await;
            let built = built.with_context(failed)?;
            let image = Image {
                path: built.disk(),
                system: host.system(),
                esp: built.esp(),
            };
            self.images.insert(name.clone(), image);
        }
        Ok(())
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
    let mut images = Images {
        dir,
        images: BTreeMap::new(),
    };
    images
        .extend(declared, evaluate, locket, hosts, daemon)
        .await?;
    Ok(images)
}

/// Has the driver of each of `hosts` of `drivers` make its machine from its image of `images`,
/// with its credential of `locket` under `root`, printing a line for each; returns the hosts
/// made.
///
/// # Errors
///
/// A host without its image, its credential failing to derive, and a driver failing, naming
/// its host.
pub async fn machines(
    declared: &Declared,
    drivers: &BTreeMap<Name, &dyn Driver>,
    locket: &Locket,
    root: &Seed<Root>,
    images: &Images,
    hosts: &[Name],
) -> Result<Vec<Name>> {
    let mut made = Vec::new();
    for name in hosts {
        let required = &declared.required.hosts[name];
        let image = images
            .get(name)
            .with_context(|| format!("missing image of host `{name}`"))?;
        let credential = locket.credential(root, locket.host(name)?)?;
        let machine = drivers[name]
            .create(required, image, &credential)
            .await
            .with_context(|| format!("failed to create the machine of host `{name}`"))?;
        let line = Line::new(Mark::Done, name.as_str().into())
            .with(render::Detail::Text(format!("created `{}`", machine.id)));
        anstream::println!(
            "{}",
            render::Layout::stdout().table([&line.name]).line(&line)
        );
        made.push(name.clone());
    }
    Ok(made)
}
