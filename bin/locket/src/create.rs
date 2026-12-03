//! How a machine comes to exist: one way for each place a host runs, as its
//! [`Machine`](declaration::Machine) states.
//!
//! | `Machine` | Created by | How |
//! |---|---|---|
//! | `Own`, a Darwin platform | `locket deploy` on the Mac | switched there while the log holds no `Status` of it ([`switch`]) |
//! | `Own`, a Linux platform | its owner, from `locket build image <host>` | [`Disks::stamp`] to `<host>.raw` in locket's cache, which the machine boots |
//! | `Guest` | `locket deploy` on its hypervisor | [`Disks::write`] to its disk ([`guest`]), which the Mac's launchd agent boots |
//! | `Cloud` | `locket deploy`'s accounts section | [`Disks`] as [`provision::Images`]: the image its instance boots, which the project keeps once imported, and its credential as a volume ([`build::volume`]); refused before the project changes when the project keeps no such image and this machine cannot build it ([`Disks::unbuildable`]) |
//!
//! [`Disks::stamp`] is the one way from a host to a disk that carries its credential: the image the
//! host boots, evaluated and built, written with the host's credential. A cloud host's image
//! carries none and its credential comes as a volume, which the host's system takes at its first
//! boot. `deploy` builds what this machine builds of them before anything changes ([`realise`]),
//! and then takes the log's folds ([`folds`]), waiting for a log whose host it has just
//! created.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs::{DirBuilder, File};
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use declaration::Host;
use futures_util::future::LocalBoxFuture;
use identity::{Name, Root, Seed};
use log::Log;
use nix::{Config, Daemon, Derivation, StorePath, System};
use protocol::Folds;
use provision::Failure;

use crate::Help;
use crate::darwin::Mac;
use crate::deploy::QUIET;
use crate::layout::{self, Table};
use crate::live::Live;
use crate::reach::warn_skipped;

/// The boot disks of a locket's hosts: each host's image, which `flake` gives, built through the
/// local nix daemon and its remote builders, and written with the host's credential, which `root`
/// derives.
#[derive(Debug)]
pub(crate) struct Disks<'a> {
    flake: &'a build::Flake<'a>,
    root: &'a Seed<Root>,
    /// The cloud hosts whose project keeps no image their new instance boots.
    imports: RefCell<BTreeSet<String>>,
}

impl<'a> Disks<'a> {
    /// Returns the disks of the hosts of `flake`, under `root`.
    pub(crate) fn new(flake: &'a build::Flake<'a>, root: &'a Seed<Root>) -> Self {
        Disks {
            flake,
            root,
            imports: RefCell::default(),
        }
    }

    /// Returns whether the project of the cloud host `host` keeps no image its new instance
    /// boots, as an observation found ([`provision::Images::imports`]).
    pub(crate) fn imports(&self, host: &Name) -> bool {
        self.imports.borrow().contains(host.as_str())
    }

    /// Returns the locket's declaration.
    pub(crate) fn declaration(&self) -> &'a declaration::Locket {
        self.flake.declaration()
    }

    /// Evaluates the image a new machine for the NixOS host `host` boots
    /// ([`build::Flake::boot_image`]), builds it through `daemon` ([`Disks::build`]), and writes
    /// it with the host's credential to a new file at `path`. Returns the image's store path.
    ///
    /// # Errors
    ///
    /// The image failing to evaluate or to build, the host's credential failing to derive, and
    /// the disk failing to write, which includes a file already at `path`.
    pub(crate) async fn write(
        &self,
        host: &Host,
        daemon: &mut Daemon,
        path: &Path,
    ) -> Result<StorePath> {
        let link = tempfile::tempdir()?;
        let image = self.build(host, daemon, link.path()).await?;
        self.stamp(host, image, path).await
    }

    /// Writes `image`, the image a new machine for the NixOS host `host` boots, with the host's
    /// credential to a new file at `path`. Returns the image's store path.
    ///
    /// # Errors
    ///
    /// The host's credential failing to derive, and the disk failing to write, which includes a
    /// file already at `path`.
    pub(crate) async fn stamp(
        &self,
        host: &Host,
        image: build::Image,
        path: &Path,
    ) -> Result<StorePath> {
        let credential = self.flake.declaration().credential(self.root, host)?;
        let built = image.store_path().clone();
        let stamped = path.to_owned();
        tokio::task::spawn_blocking(move || image.stamp(&credential, stamped))
            .await?
            .with_context(|| format!("failed to write `{}`", path.display()))?;
        Ok(built)
    }

    /// Evaluates the image a new machine for the NixOS host `host` boots and builds it through
    /// `daemon`, rooted by a link in the directory `link`; an image the store holds is not built
    /// again.
    ///
    /// # Errors
    ///
    /// The image failing to evaluate or to build.
    pub(crate) async fn build(
        &self,
        host: &Host,
        daemon: &mut Daemon,
        link: &Path,
    ) -> Result<build::Image> {
        self.image(host)
            .await?
            .build(daemon, &link.join("image"), |_| {})
            .await
            .with_context(|| format!("failed to build the image of host `{}`", host.name()))
    }

    /// Returns `host`'s platform when this machine cannot give the image a new machine for it
    /// boots: nix here builds no such platform, itself or on a builder ([`Config::builds`]), and
    /// the store lacks the image. `None` when it can.
    ///
    /// # Errors
    ///
    /// `host` undeclared, nix's settings failing to read, the image failing to evaluate, and the
    /// local nix daemon failing to answer.
    pub(crate) async fn unbuildable(&self, host: &Name) -> Result<Option<nix::Platform>> {
        let host = self.declaration().host(host)?;
        let platform = host.platform();
        let config = Config::show()
            .await
            .context("failed to read the nix settings")?;
        if config.builds(platform) {
            return Ok(None);
        }
        let image = self.image(host).await?;
        let mut daemon = Daemon::connect(Daemon::SOCKET)
            .await
            .context("failed to connect to the local nix daemon")?;
        let built = image
            .built(&mut daemon)
            .await
            .with_context(|| format!("failed to query the nix store for `{}`", image.out_path()))?;
        Ok((!built).then_some(platform))
    }

    /// Evaluates the image a new machine for `host` boots.
    pub(crate) async fn image(&self, host: &Host) -> Result<Derivation<build::Image>> {
        self.flake
            .boot_image(host)
            .await
            .with_context(|| format!("failed to evaluate the image of host `{}`", host.name()))
    }
}

impl provision::Images for Disks<'_> {
    /// Evaluates the image a new machine for `host` boots, and says why this machine cannot give
    /// its disk ([`Disks::unbuildable`]), with the remedy.
    fn image<'b>(
        &'b self,
        host: &'b str,
    ) -> LocalBoxFuture<'b, Result<provision::BootImage, Failure>> {
        Box::pin(async move {
            let image = async {
                let name: Name = host.parse()?;
                let declared = self.declaration().host(&name)?;
                let digest = self.image(declared).await?.out_path().digest();
                let unavailable = self.unbuildable(&name).await?.map(|platform| {
                    format!(
                        "nix on this machine builds no {platform}; run `deploy` on a machine that \
                         builds {platform}, or give this one a builder for it"
                    )
                });
                Ok::<_, anyhow::Error>(provision::BootImage {
                    digest,
                    unavailable,
                })
            };
            image.await.map_err(|error| failure(&error))
        })
    }

    fn imports(&self, host: &str) {
        self.imports.borrow_mut().insert(host.to_owned());
    }

    /// Returns the disk of the image a new machine for `host` boots, built through a connection
    /// of its own to the local nix daemon, open for reading in the store.
    fn disk<'b>(&'b self, host: &'b str) -> LocalBoxFuture<'b, Result<File, Failure>> {
        Box::pin(async move {
            let disk = async {
                let host = self.declaration().host(&host.parse()?)?;
                let mut daemon = Daemon::connect(Daemon::SOCKET)
                    .await
                    .context("failed to connect to the local nix daemon")?;
                let link = tempfile::tempdir()?;
                let image = self.build(host, &mut daemon, link.path()).await?;
                Ok::<_, anyhow::Error>(File::open(image.disk())?)
            };
            disk.await.map_err(|error| failure(&error))
        })
    }

    /// Returns `host`'s credential as a volume ([`build::volume`]), written in a temporary
    /// directory, which is removed before it returns.
    fn volume<'b>(&'b self, host: &'b str) -> LocalBoxFuture<'b, Result<File, Failure>> {
        Box::pin(async move {
            let volume = async {
                let host = self.declaration().host(&host.parse()?)?;
                let credential = self.declaration().credential(self.root, host)?;
                let directory = tempfile::tempdir()?;
                let path = directory.path().join("volume.raw");
                let written = path.clone();
                tokio::task::spawn_blocking(move || build::volume(&credential, written)).await??;
                Ok::<_, anyhow::Error>(File::open(&path)?)
            };
            volume.await.map_err(|error| failure(&error))
        })
    }
}

/// Returns `error`, of [`provision::Images`], as the failure of the change that needed the disk,
/// its chain joined: unknown when the local nix daemon failed to answer
/// ([`nix::Error::is_transient`]), refused otherwise.
fn failure(error: &anyhow::Error) -> Failure {
    let message = format!("{error:#}");
    let mut causes = error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<nix::Error>());
    if causes.any(nix::Error::is_transient) {
        Failure::Unknown(message)
    } else {
        Failure::Refused(message)
    }
}

/// Makes this Mac, `mac`, its host: has sudo ask for the password when it needs one, then builds
/// `derivation`, the host's system, through `daemon` and switches to it, as a bar of `live` in
/// `table`.
///
/// # Errors
///
/// The password refused, and the build or the switch failing.
pub(crate) async fn switch(
    mac: &Mac<'_>,
    derivation: &Derivation<System>,
    daemon: &mut Daemon,
    live: &Live,
    table: Table,
) -> Result<()> {
    let host = mac.host().name();
    mac.authorize(derivation)?;
    let mut bar = live.bar(table, &host.as_str().into(), "switching");
    mac.switch(derivation, daemon, &mut bar)
        .await
        .with_context(|| format!("failed to switch host `{host}`"))?;
    bar.clear();
    Ok(())
}

/// Builds through `daemon` what this machine builds of a deploy's machines, before anything
/// changes, each as a bar of `live` in `table`: `mac`, this Mac's host with its system, which it
/// builds itself; the image of each of `guests`, the Mac's guests it creates, refusing one the
/// store lacks where nix on this Mac builds no Linux; and the image of each of `created`, the
/// cloud hosts whose instance the accounts section creates, whose project keeps no image it
/// boots ([`Disks::imports`]): the plan has refused one whose image this machine cannot give.
/// Every output stays a temporary root of `daemon`'s connection, so the store keeps it while
/// `deploy` runs.
///
/// # Errors
///
/// A system or image failing to evaluate or to build, the store or nix's settings failing to
/// answer, and a guest's image the store lacks where nix on this Mac builds no Linux.
pub(crate) async fn realise(
    disks: &Disks<'_>,
    mac: Option<(&Host, &Derivation<System>)>,
    guests: &BTreeSet<Name>,
    created: &BTreeSet<Name>,
    daemon: &mut Daemon,
    live: &Live,
    table: Table,
) -> Result<()> {
    let link = tempfile::tempdir()?;
    if let Some((host, system)) = mac {
        let name = host.name();
        let _bar = live.bar(table, &name.as_str().into(), "building");
        system
            .build(daemon, &link.path().join("system"), |_| {})
            .await
            .with_context(|| format!("failed to build the system of host `{name}`"))?;
    }
    for name in guests {
        if let Some(platform) = disks.unbuildable(name).await? {
            return Err(Help::new(
                format!("failed to build the image of host `{name}` for {platform}"),
                format!(
                    "add a builder of {platform} to this Mac's nix, such as nix-darwin's \
                     `nix.linux-builder`"
                ),
            )
            .into());
        }
    }
    let cloud = created.iter().filter(|name| disks.imports(name));
    for name in guests.iter().chain(cloud) {
        let _bar = live.bar(table, &name.as_str().into(), "building");
        let host = disks.declaration().host(name)?;
        disks.build(host, daemon, link.path()).await?;
    }
    Ok(())
}

/// Creates `guest`, a guest of `mac`, this Mac, whose disk is absent: creates the guest's
/// directory when it is absent, and writes the guest's disk ([`build::disk`]) with the Mac's
/// disks through `daemon`, its image built once [`realise`] has. The Mac's system runs the guest
/// once its disk exists.
///
/// # Errors
///
/// The image failing to evaluate or to build, the directory failing to create, and the disk
/// failing to write.
pub(crate) async fn guest(mac: &Mac<'_>, guest: &Host, daemon: &mut Daemon) -> Result<()> {
    let disks = mac.disks();
    let name = guest.name();
    let path = build::disk(name);
    let directory = path.parent().unwrap_or(&path);
    match DirBuilder::new().mode(0o700).create(directory) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
            return Err(error)
                .with_context(|| format!("failed to create `{}`", directory.display()));
        }
        _ => {}
    }
    let written = disks.write(guest, daemon, &path).await?;
    eprintln!(
        "wrote disk of host `{name}` at {}, {written}",
        path.display()
    );
    Ok(())
}

/// Folds the log's [`Folds`] from `log`, whose host is `host`, waiting for the log to answer for
/// as long as [`QUIET`]: a log whose host this run created answers once its machine boots. Says
/// on standard error when the newest `Declaration` is one this locket skips ([`warn_skipped`]).
///
/// # Errors
///
/// The log refusing the fold, and no answer within [`QUIET`], which names the console log of
/// `host` when it is a guest of `mac`, this Mac.
pub(crate) async fn folds(log: &Log, host: &Name, mac: Option<&Mac<'_>>) -> Result<Folds> {
    let unbounded = log.timeout(None);
    let Ok(folds) = tokio::time::timeout(QUIET, Folds::fold(&unbounded)).await else {
        let console = mac
            .filter(|mac| mac.guests().any(|guest| guest.name() == host))
            .map(|_| build::disk(host).with_file_name("console.log"));
        let message = format!(
            "log host `{host}` did not answer within {}",
            layout::duration(QUIET)
        );
        return Err(match console {
            Some(console) => Help::new(
                message,
                format!("see its console log `{}`", console.display()),
            )
            .into(),
            None => anyhow::anyhow!(message),
        });
    };
    let folds = folds.with_context(|| format!("failed to read the log of host `{host}`"))?;
    warn_skipped(log, host).await?;
    Ok(folds)
}
