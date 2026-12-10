//! The deploy: the locket's files stated as one declaration, shown, and on consent made so.
//!
//! 1. Nix evaluates the files once ([`Nix::evaluate`](crate::nix::Nix::evaluate)), and each app's
//!    flake; the declaration is stated from them, the release and what the key derives, at the
//!    serial after the one running. Each host's system and each app is a store path and the
//!    derivation that makes it: nothing need be built for it to be stated.
//! 2. The operator's kernel learns the declaration running from the hosts and the log, and asks
//!    each provider its plan. The [`Plan`] is shown; `diff` stops here.
//! 3. On consent: this Mac is brought in where the files name it; each provider applies its plan;
//!    the declaration is signed, handed to each host that does not keep it and published, unless
//!    it states what the one running states and no attempt of that serial was rejected, in which
//!    case it is not signed again.
//! 4. Each builder is copied the derivations it builds that its store lacks, from this machine's
//!    store; then each host is followed until it runs the declaration, an attempt of its serial
//!    failed, or nothing has moved for [`QUIET`](crate::watch::QUIET).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal as _, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use identity::{Credential, Names, Root, Seed};
use kernel::{Kernel, Message};
use log::{Offset, Put, When};
use manifest::{Class, Evaluated, Keys};
use schema::declaration::{Declaration, Platform, Signed};
use schema::kernel::Declare;
use schema::nix::{Import, Missing, STORE, StorePath};
use schema::{Event as _, Name, native, setting};

use crate::nix::Nix;
use crate::operator::{Opened, reached};
use crate::plan::{self, Plan, Providers, Stating};
use crate::{Address, Exit, Line, Machine, Mark, Operator, Running, Within, darwin, watch};

/// How a person consents to a deploy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// Shows what would change, and changes nothing: `diff`.
    Diff,
    /// Asks at the terminal before anything changes.
    Ask,
    /// Consents to the changes as shown: `--yes`.
    Yes,
}

/// Why the command refuses.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The files state no declaration.
    #[error(transparent)]
    Manifest(manifest::Error),
    /// Nix does not evaluate the files, or an app's flake.
    #[error("nix refused the files")]
    Nix(#[source] crate::nix::Error),
    /// A path the command grants is not under its kernel's root.
    #[error("`{}` is not under the kernel's root", .0.display())]
    Outside(PathBuf),
    /// The operator's kernel keeps a declaration, and the log does not answer.
    #[error("the log does not answer")]
    Unreachable(#[source] log::Error),
    /// No host keeps a declaration, and the operator's kernel keeps none.
    #[error("no declaration is published")]
    Undeclared,
    /// The deploy changes something, and standard input is no terminal to ask at.
    #[error("standard input is not a terminal to ask at; pass `--yes` to consent")]
    Unasked,
    /// The person did not consent.
    #[error("deploy cancelled")]
    Cancelled,
    /// Another deploy published a declaration after the one this deploy read.
    #[error("another deploy published a declaration first")]
    Superseded,
    /// This machine is named as a Mac the files state, to be brought in, and is of another
    /// platform.
    #[error("this machine is `{host}`, which the files state on {stated}, and is {machine}")]
    Platform {
        /// The host.
        host: Name,
        /// The host's platform, as the files state it.
        stated: Platform,
        /// Nix's system of this machine.
        machine: String,
    },
    /// This machine is no host of a locket, and `-C` names no locket's files.
    #[error("this machine is no host of a locket; name the locket's files with `-C`")]
    Unfound,
    /// The command names a locket other than the one this machine is a host of.
    #[error("this machine is a host of the locket `{member}`, not `{named}`")]
    Foreign {
        /// The locket the command names.
        named: Name,
        /// The locket this machine is a host of.
        member: Name,
    },
    /// Another deploy of the locket runs on this machine.
    #[error("another deploy of `{0}` runs on this machine")]
    Locked(Name),
}

/// How long a host this deploy does not make is given to take the declaration handed to it.
const HANDED: Duration = Duration::from_secs(10);

/// Deploys the locket `locket` of the files `within` finds, or the one they state, under the key
/// `root`, from `machine`: states the declaration, shows the plan, and as `consent` allows makes
/// it so and follows every host to it, writing what a person reads to `out`.
///
/// # Errors
///
/// Returns a [`Refusal`] before anything outside the locket changes, and the errors of the files,
/// the kernel, the log and `out`.
pub async fn deploy(
    root: &Seed<Root>,
    within: &Within,
    locket: Option<&Name>,
    machine: Machine,
    consent: Consent,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let directory = within.files();
    let nix = machine.nix();
    let printed = nix.evaluate(directory).await.map_err(Refusal::Nix)?;
    let opened = Opened::read(directory, &printed.lockets, locket)?;
    let (files, stated_locket) = (&opened.directory.files, &opened.locket);
    let mut evaluated = Evaluated::hosts(&printed).map_err(Refusal::Manifest)?;
    for (name, source) in manifest::apps(stated_locket).map_err(Refusal::Manifest)? {
        let app = nix.app(&source).await.map_err(Refusal::Nix)?;
        evaluated.apps.insert(name, app);
    }
    let release = machine.release.stated()?;
    let tokens = opened.directory.tokens(root)?;
    let command = manifest::command(files, &release, &tokens, &given(&machine)?)
        .map_err(Refusal::Manifest)?;
    let (secrets, _) =
        manifest::secrets(files, stated_locket, &release, &evaluated).map_err(Refusal::Manifest)?;
    let keys = Keys {
        credentials: credentials(root, stated_locket),
        sealed: opened
            .directory
            .sealed(root, &opened.seed(root), &secrets)?,
    };
    let mut declared = manifest::declare(files, stated_locket, &release, &evaluated, &keys)
        .map_err(Refusal::Manifest)?;
    let operator = Operator::new(root, Address::from(stated_locket), machine);
    let _held = operator.lock()?;
    let kernel = operator.kernel(command.clone()).await?;
    let (running, kept) = operator.running(&kernel).await?;
    let serial = running
        .as_ref()
        .map_or(1, |running| running.declaration.serial + 1);
    declared.declaration.serial = serial;
    let held = running.as_ref().map(|running| &running.declaration);
    let reported = match &running {
        Some(_) => reached(|| darwin::reported(kernel.log(), operator.machine()))
            .await
            .map_err(Refusal::Unreachable)?,
        None => BTreeSet::new(),
    };
    let bring_in = darwin::brought_in(stated_locket, operator.machine(), &reported)?.cloned();
    let records = |addresses: &BTreeMap<Name, Vec<String>>, making: &BTreeSet<Name>| {
        manifest::records(
            files,
            stated_locket,
            &release,
            &evaluated,
            addresses,
            making,
        )
    };
    let stating = Stating {
        running: held,
        declared: &declared,
        keys: &keys,
        records: &records,
        bring_in,
    };
    let providers = Providers {
        kernel: &kernel,
        command: &command,
        accounts: &files.accounts,
    };
    let plan = Plan::ask(providers, &stating)
        .await
        .map_err(Refusal::Manifest)?;
    let unchanged = held.filter(|held| plan::same(held, plan.declaration()));
    let rejected = match unchanged {
        Some(held) => watch::rejected(&kernel, held).await?,
        None => false,
    };
    write!(out, "{plan}")?;
    if rejected {
        let text = format!(
            "an attempt of serial {} was rejected: the declaration is signed again at serial {serial}",
            serial - 1
        );
        writeln!(out, "{}", Line::new(Mark::Note, text))?;
    }
    if consent == Consent::Diff || plan.failed() {
        return Ok(if plan.failed() {
            Exit::Failed
        } else {
            Exit::Converged
        });
    }
    if (plan.changes() || rejected) && consent == Consent::Ask && !ask(plan.question()).await? {
        return Err(Refusal::Cancelled.into());
    }
    if let Some(host) = plan.bring_in() {
        writeln!(out, "{}", darwin::bringing(host))?;
        let system = (declared.declaration.hosts.get(host))
            .and_then(|stated| stated.system.as_ref())
            .context("the Mac brought in states a system")?;
        let credential = keys.credentials[host].to_bytes().to_vec();
        let brought = darwin::bring_in(operator.machine(), &system.derivation, &credential).await;
        writeln!(out, "{}", darwin::brought(host, &brought))?;
        if brought.is_err() {
            return Ok(Exit::Failed);
        }
    }
    if !images(operator.machine(), &plan, out).await?
        || !plan.apply(providers, &stating, out).await?
    {
        return Ok(Exit::Failed);
    }
    let after = running.as_ref().and_then(|running| running.offset);
    let signs = running.is_none() || plan.declares() || rejected;
    let current = match running {
        Some(running) if !signs => running,
        _ => keep(&kernel, &operator, plan.declaration())?,
    };
    let behind = watch::behind(&current.declaration, &kept);
    hand(&kernel, &behind, plan.making(), &current.signed).await;
    let current = if signs {
        publish(&kernel, current, after).await?
    } else {
        current
    };
    if !copy(&kernel, nix_of(&operator), &current.declaration, out).await? {
        return Ok(Exit::Failed);
    }
    watch::follow(&kernel, &current.declaration, out).await
}

/// Returns nix, as the machine of `operator` runs it.
fn nix_of(operator: &Operator) -> Nix<'_> {
    operator.machine().nix()
}

/// Returns each host's credential of `locket`, which the key `root` derives on its relay.
fn credentials(
    root: &Seed<Root>,
    locket: &manifest::Locket,
) -> BTreeMap<Name, Credential<identity::Host>> {
    let credential = |host: &Name| {
        let names = Names {
            locket: locket.name.clone(),
            host: host.clone(),
        };
        Credential::new(root, names, locket.relay.clone())
    };
    let hosts = locket.hosts.keys();
    hosts.map(|host| (host.clone(), credential(host))).collect()
}

/// Returns the directory of the images the providers of the command's kernel make machines from,
/// in the machine's state: each a copy of the image of the release a deploy realised.
fn images_of(machine: &Machine) -> PathBuf {
    machine.directories.state.join("images")
}

/// Returns the directory of the guests the machine runs, in its state, which a provider of guests
/// writes each guest's disk in.
fn guests_of(machine: &Machine) -> PathBuf {
    machine.directories.state.join("guests")
}

/// Returns the settings the command gives the components of its kernel: the directory of images
/// and the directory of guests, as a grant under the kernel's root names each.
///
/// # Errors
///
/// Returns [`Refusal::Outside`] where one is not under the kernel's root.
pub fn given(machine: &Machine) -> Result<BTreeMap<String, String>, Refusal> {
    let root = &machine.directories.root;
    let images = granted(root, &images_of(machine))?;
    let guests = granted(root, &guests_of(machine))?;
    Ok(BTreeMap::from([
        (setting::IMAGES.to_owned(), images),
        (setting::GUESTS.to_owned(), guests),
    ]))
}

/// Realises the image of the release of each platform `plan` makes a machine of, through nix, and
/// copies it into the directory of images, as its provider reads it; writes a line of each it
/// fails to. Returns whether each was copied.
///
/// # Errors
///
/// Returns the error of `out`.
async fn images(machine: &Machine, plan: &Plan, out: &mut (dyn Write + Send)) -> Result<bool> {
    let platforms: BTreeSet<Platform> = plan
        .making()
        .iter()
        .filter_map(|host| plan.declaration().hosts.get(host))
        .map(|host| host.platform)
        .filter(|&platform| Class::from(platform) == Class::Nixos)
        .collect();
    let mut copied = true;
    for platform in platforms {
        let image = manifest::image(platform);
        let realised = async {
            let flake = machine
                .release
                .flake
                .as_deref()
                .context("no release flake: `LOCKET_FLAKE` is not set")?;
            let output = PathBuf::from(machine.nix().image(flake, platform).await?.to_string());
            let directory = images_of(machine);
            std::fs::create_dir_all(&directory)
                .with_context(|| format!("failed to make `{}`", directory.display()))?;
            let from =
                under(&machine.directories.root, &output).join(format!("base-{platform}.raw.zst"));
            std::fs::copy(&from, directory.join(&image))
                .with_context(|| format!("failed to copy `{}`", from.display()))?;
            anyhow::Ok(())
        };
        if let Err(error) = realised.await {
            copied = false;
            let text = format!("image of {platform}: {error:#}");
            writeln!(out, "{}", Line::new(Mark::Failed, text))?;
        }
    }
    Ok(copied)
}

/// Returns the absolute path `path` under `root`.
fn under(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

/// Returns `path` as a `filesystem` grant names it: absolute, under the kernel's `root`.
///
/// # Errors
///
/// Returns [`Refusal::Outside`] for a path not under `root`.
fn granted(root: &Path, path: &Path) -> Result<String, Refusal> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Refusal::Outside(path.to_owned()))?;
    Ok(Path::new("/").join(relative).display().to_string())
}

/// Signs `declaration` under the locket's key and has `kernel` keep it; returns it unpublished.
///
/// # Errors
///
/// Returns the error of the kernel that refuses it.
fn keep(kernel: &Kernel, operator: &Operator, declaration: &Declaration) -> Result<Running> {
    let signed = Signed::sign(declaration, &operator.seed());
    kernel
        .declare(signed.clone())
        .map_err(|error| anyhow!(error).context("the kernel refused the declaration"))?;
    Ok(Running {
        signed,
        declaration: declaration.clone(),
        offset: None,
    })
}

/// Publishes the declaration of `kept` on the log, conditional on the newest event being at
/// `after`, or there being none; returns it with its offset.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] where another declaration was published after `after`, and the
/// errors of the log.
async fn publish(kernel: &Kernel, kept: Running, after: Option<Offset>) -> Result<Running> {
    let put = Put {
        topic: Signed::TOPIC,
        key: String::new(),
        value: Some(schema::encode(&kept.signed)),
        when: Some(after.map_or(When::Absent, When::At)),
    };
    let log = kernel.log();
    match reached(|| log.append(vec![put.clone()])).await {
        Ok(offsets) => Ok(Running {
            offset: Some(offsets.start),
            ..kept
        }),
        Err(log::Error::Conflict { .. }) => Err(Refusal::Superseded.into()),
        Err(error) => Err(anyhow!(error).context("failed to publish the declaration")),
    }
}

/// Hands each of `hosts` the signed declaration `signed`, at once: a host whose machine this
/// deploy makes, which `making` names, until [`QUIET`](watch::QUIET) has passed, as its machine
/// starts while the deploy goes on; any other once, given [`HANDED`] to take it. One it does not
/// reach takes the declaration from the log.
async fn hand(kernel: &Kernel, hosts: &[Name], making: &BTreeSet<Name>, signed: &Signed) {
    let component = Name::from_static(native::KERNEL);
    let handed = hosts.iter().map(|host| {
        let request = Declare {
            signed: signed.clone(),
        };
        let component = &component;
        async move {
            if making.contains(host) {
                let deadline = tokio::time::Instant::now() + watch::QUIET;
                while tokio::time::Instant::now() < deadline {
                    let handed = kernel.request(component, Some(host), component, request.clone());
                    match handed.await {
                        Err(schema::Error::Retry(_)) => {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                        }
                        Ok(_) | Err(_) => return,
                    }
                }
            } else {
                let handed = kernel.request(component, Some(host), component, request);
                let _handed = tokio::time::timeout(HANDED, handed).await;
            }
        }
    });
    futures::future::join_all(handed).await;
}

/// Copies each builder of `declaration` the derivations it builds that its store lacks: the
/// closure of each in this machine's store, less what the builder holds, exported here and
/// imported there. Writes a line of each builder it does not reach; returns whether each holds
/// them.
///
/// # Errors
///
/// Returns the error of `out`.
async fn copy(
    kernel: &Kernel,
    nix: Nix<'_>,
    declaration: &Declaration,
    out: &mut (dyn Write + Send),
) -> Result<bool> {
    let mut copied = true;
    for builder in &declaration.builders {
        let mut derivations: Vec<StorePath> = declaration
            .builds(builder)
            .map(|built| built.derivation.path.clone())
            .collect();
        derivations.sort();
        derivations.dedup();
        if derivations.is_empty() {
            continue;
        }
        if let Err(error) = copy_to(kernel, nix, declaration, builder, &derivations).await {
            copied = false;
            let text = format!("{builder}: not copied its derivations: {error:#}");
            writeln!(out, "{}", Line::new(Mark::Failed, text))?;
        }
    }
    Ok(copied)
}

/// Copies `builder` of `declaration` the closure of `derivations` its store lacks, sent again
/// with backoff while it answers `retry`.
///
/// # Errors
///
/// Returns nix's error, the request's, or an error where no component of `builder` exports
/// `locket:nix/store`.
async fn copy_to(
    kernel: &Kernel,
    nix: Nix<'_>,
    declaration: &Declaration,
    builder: &Name,
    derivations: &[StorePath],
) -> Result<()> {
    let store = (declaration.components.iter())
        .find(|(_, component)| {
            component.runs_on(builder)
                && component.world.exports.iter().any(|export| export == STORE)
        })
        .map(|(name, _)| name.clone())
        .with_context(|| format!("no component of `{builder}` exports `{STORE}`"))?;
    let requisites = nix.requisites(derivations).await?;
    let sender = Name::from_static(native::KERNEL);
    let deadline = tokio::time::Instant::now() + plan::ASK;
    loop {
        let missing = plan::ask(
            kernel,
            Some(builder),
            &store,
            &Missing {
                paths: requisites.clone(),
            },
        )
        .await
        .map_err(|error| anyhow!(error))?;
        if missing.is_empty() {
            return Ok(());
        }
        let message = Message {
            value: Import,
            streams: vec![nix.export(&missing)?],
        };
        match kernel
            .request::<Import>(&sender, Some(builder), &store, message)
            .await
        {
            Ok(_) => return Ok(()),
            Err(schema::Error::Retry(_)) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(error) => return Err(anyhow!(error)),
        }
    }
}

/// Asks `question` at the terminal, and returns whether the answer is `y` or `yes`.
///
/// # Errors
///
/// Returns [`Refusal::Unasked`] where standard input is no terminal, and the error of reading
/// it.
async fn ask(question: String) -> Result<bool> {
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
    use super::*;

    // A path the command grants is absolute under its kernel's root.
    #[test]
    fn a_granted_path_is_under_the_kernel_s_root() {
        assert_eq!(
            granted(Path::new("/tmp/root"), Path::new("/tmp/root/images")).expect("under"),
            "/images"
        );
        assert_eq!(
            granted(Path::new("/"), Path::new("/home/dyl/images")).expect("under"),
            "/home/dyl/images"
        );
        assert!(matches!(
            granted(Path::new("/tmp/root"), Path::new("/images")),
            Err(Refusal::Outside(_))
        ));
    }
}
