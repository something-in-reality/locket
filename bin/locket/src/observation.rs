//! [`Observation`]: what was last observed of a locket, from which `diff` runs a change in the
//! simulation.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use atomic_write_file::AtomicWriteFile;
use atomic_write_file::unix::OpenOptionsExt as _;
use kernel::Database;
use schema::certificate::Certificate;
use schema::database::Topic;
use schema::declaration::{Declaration, Signed};
use schema::kernel::Status;
use schema::nix::{Stage, StorePath, Switch};
use schema::{Hostname, Name};
use serde::{Deserialize, Serialize};
use simulation::Boot;
use simulation::vendors::Read;

use crate::Refusal;
use crate::deploy::Observed;
use crate::operator::{Local, reached};

/// What was observed of a locket at one time. It contains no key: the declaration's items are
/// sealed to their hosts, and no request's token is part of a [`Read`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Observation {
    /// When it was observed, since the Unix epoch.
    pub(crate) at: Duration,
    /// The declaration the hosts run; `None` before the locket's first deploy.
    pub(crate) running: Option<Signed>,
    /// The serial of the declaration each responding host stores, if any.
    pub(crate) serials: BTreeMap<Name, Option<u64>>,
    /// Each host's newest status.
    pub(crate) statuses: BTreeMap<Name, Status>,
    /// Each host's newest switch.
    pub(crate) switches: BTreeMap<Name, Switch>,
    /// Each name that has a certificate.
    pub(crate) certificates: BTreeSet<Hostname>,
    /// What each system of the running declaration boots, by its derivation, where this machine's
    /// store has it.
    pub(crate) boots: BTreeMap<StorePath, Boot>,
    /// Each response that a provider read from its vendor to plan, in order.
    pub(crate) reads: Vec<Read>,
}

impl Observation {
    /// Returns what `observed`, the state a deploy plans from, and the database and the vendors'
    /// responses of `local`, the kernel that read it and asked the providers, show of the locket,
    /// whose systems boot what `boots` has for them.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Unreachable`] if the database stops responding.
    pub(crate) async fn of(
        observed: &Observed,
        local: &Local,
        boots: &BTreeMap<StorePath, Boot>,
    ) -> Result<Observation> {
        let running = observed.running.as_ref();
        let published = running.filter(|running| running.published.is_some());
        let certificates = match published {
            Some(_) => certificates(&local.database()).await?,
            None => BTreeSet::new(),
        };
        let systems = observed.declaration().map(derivations).unwrap_or_default();
        let boots = systems.into_iter().filter_map(|derivation| {
            let boot = boots.get(&derivation)?.clone();
            Some((derivation, boot))
        });
        let at = local.kernel.now().duration_since(UNIX_EPOCH);
        Ok(Observation {
            at: at.unwrap_or_default(),
            running: running.map(|running| running.signed.clone()),
            serials: observed.serials.clone(),
            statuses: observed.statuses.clone(),
            switches: observed.switches.clone(),
            certificates,
            boots: boots.collect(),
            reads: local.reads(),
        })
    }

    /// Returns the system that `host` was observed to run: the one it last switched to, or `None`
    /// if its newest switch did not succeed or it recorded none.
    pub(crate) fn system(&self, host: &Name) -> Option<&StorePath> {
        let switch = self.switches.get(host)?;
        let switched = matches!(switch.stage, Stage::Done(Ok(())));
        switch.system.as_ref().filter(|_| switched)
    }

    /// Writes the observation to the file `path`, which only its owner can read.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub(crate) fn write(&self, path: &Path) -> Result<()> {
        let written = || {
            if let Some(directory) = path.parent() {
                std::fs::create_dir_all(directory)?;
            }
            let mut options = AtomicWriteFile::options();
            let mut file = options.mode(0o600).preserve_mode(false).open(path)?;
            file.write_all(&schema::encode(self))?;
            file.commit()
        };
        written().with_context(|| format!("failed to write `{}`", path.display()))
    }

    /// Returns the observation in the file `path`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Unobserved`] if there is no such file, or another version of the command
    /// wrote it, and an error if it cannot be read.
    pub(crate) fn read(path: &Path) -> Result<Observation> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(schema::decode(&bytes).map_err(|_| Refusal::Unobserved)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(Refusal::Unobserved.into())
            }
            Err(error) => {
                Err(error).with_context(|| format!("failed to read `{}`", path.display()))
            }
        }
    }
}

/// Returns the derivation of each host's system in `declaration`.
pub(crate) fn derivations(declaration: &Declaration) -> BTreeSet<StorePath> {
    let systems = declaration.systems().into_values();
    systems.map(|system| system.derivation).collect()
}

/// Returns each name that has a certificate in `database`.
///
/// # Errors
///
/// Returns [`Refusal::Unreachable`] if the database does not respond.
pub(crate) async fn certificates(database: &Database) -> Result<BTreeSet<Hostname>, Refusal> {
    let certificates = Topic::<Certificate, Database>::from(database.clone());
    let table = reached(certificates.follow()).await;
    let table = table.map_err(Refusal::Unreachable)?;
    let named = table.table().iter();
    let named = named.filter_map(|(_, event)| Some(event.value.as_ref()?.name.clone()));
    Ok(named.collect())
}
