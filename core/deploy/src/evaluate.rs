//! [`evaluate`]: a locket's files to what a run declares, [`Declared`].

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result};
use build::Evaluate;
use control::{Grant, Roles, Topology, Unit};
use declaration::Locket;
use futures_util::future::try_join_all;
use identity::{Host, Id, Name, RelayUrl, Root, Seed};
use nix::{Derivation, Platform, System};
use provider::Required;

/// What a run declares: each host's evaluated system, the topology the `Declaration` states, the
/// relay, and what the locket requires of the world.
#[derive(Debug, Clone)]
pub struct Declared {
    /// The locket's name.
    pub locket: Name,
    /// Each host's system, by name.
    pub hosts: BTreeMap<Name, Evaluated>,
    /// The hosts, the store hosts and the units with their grants.
    pub topology: Topology,
    /// The relay every endpoint of the locket homes on; `None` is n0's.
    pub relay: Option<RelayUrl>,
    /// What the locket requires of the world.
    pub required: Required,
    /// What `diff` notes of the locket's files: each entry nothing names, and each module's
    /// sealed secret no host reads.
    pub notes: Vec<String>,
}

/// A host's evaluated system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluated {
    /// The host's id.
    pub id: Id<Host>,
    /// Its platform.
    pub platform: Platform,
    /// The kind of its machine, `existing` where it states none.
    pub kind: String,
    /// Its system's derivation.
    pub derivation: Derivation<System>,
    /// Its system's `configuration.json`.
    pub configuration: build::System,
}

impl Evaluated {
    /// Returns the system the derivation builds.
    #[must_use]
    pub fn system(&self) -> System {
        System::from(&self.derivation)
    }
}

/// The kind of a host that states no `machine`: [`provider::Existing`]'s.
pub const EXISTING: &str = "existing";

/// Evaluates each host of `locket` with `evaluate`, its system and configuration at once, and
/// returns what the run declares: the topology of its hosts, its store hosts and each host's
/// units, each unit's id derived from its host's seed under `root`.
///
/// # Errors
///
/// An evaluation failing, naming its host; `root` not the locket's key; and the topology refused
/// ([`control::Error`]).
pub async fn evaluate(
    locket: &Locket,
    root: &Seed<Root>,
    evaluate: &dyn Evaluate,
) -> Result<Declared> {
    let evaluations = locket.hosts().map(|host| async move {
        let (derivation, configuration) =
            tokio::try_join!(evaluate.system(host), evaluate.configuration(host))
                .with_context(|| format!("failed to evaluate host `{}`", host.name()))?;
        let kind = host
            .machine()
            .map_or(EXISTING, |machine| machine.kind.as_str());
        let evaluated = Evaluated {
            id: host.id(),
            platform: host.system(),
            kind: kind.to_owned(),
            derivation,
            configuration,
        };
        Ok::<_, anyhow::Error>((host.name().clone(), evaluated))
    });
    let own = async {
        let requirements = evaluate.requirements().await;
        requirements.context("failed to evaluate the locket's requirements")
    };
    let (hosts, requirements) = tokio::try_join!(try_join_all(evaluations), own)?;
    let hosts: BTreeMap<Name, Evaluated> = hosts.into_iter().collect();
    let configurations = (hosts.iter())
        .map(|(name, host)| (name.clone(), host.configuration.clone()))
        .collect();
    let required = build::required(locket, root, requirements, &configurations)?;
    let seed = root.child(locket.name());
    let units = hosts.iter().flat_map(|(name, host)| {
        let seed = seed.child(name);
        host.configuration
            .units
            .iter()
            .map(move |(unit, built)| Unit {
                host: host.id,
                name: unit.clone(),
                id: seed.unit(unit).id(),
                grant: Grant::clone(&built.grant),
            })
    });
    let ids = hosts.iter().map(|(name, host)| (name.clone(), host.id));
    let roles = Roles::new(locket.store().to_vec())?;
    let topology = Topology::new(ids.collect(), roles, units.collect())?;
    let notes = notes(locket, &hosts)?;
    Ok(Declared {
        notes,
        locket: locket.name().clone(),
        hosts,
        topology,
        relay: locket.membership().locket().relay().cloned(),
        required,
    })
}

/// Returns what `diff` notes of `locket` with its hosts' systems `hosts`: each user missing a
/// secret `locket.secrets` names, each secret file no host reads, and each entry nothing names
/// ([`Locket::unnamed`]).
pub(crate) fn notes(locket: &Locket, hosts: &BTreeMap<Name, Evaluated>) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    let mut read = BTreeSet::new();
    for (name, evaluated) in hosts {
        let readable = locket.host(name)?.secrets();
        let configuration = &evaluated.configuration;
        let services = (configuration.secrets.iter())
            .filter(|(_, kind)| **kind == build::SecretKind::Sealed)
            .filter_map(|(secret, _)| readable.services.get(&secret.parse().ok()?));
        read.extend(services.map(|rekeyed| &rekeyed.associated_data[0]));
        for user in &configuration.users {
            let own = readable.users.get(user);
            for secret in &configuration.user_secrets {
                let opened = secret.parse().ok().and_then(|secret| own?.get(&secret));
                match opened {
                    Some(rekeyed) => {
                        read.insert(&rekeyed.associated_data[0]);
                    }
                    None => notes.push(format!(
                        "user `{user}` of host `{name}` has no secret `{secret}`, which \
                         `locket.secrets` names; seal `users/{user}/secrets/{secret}.secret`"
                    )),
                }
            }
        }
    }
    let unread = (locket.secrets().iter()).filter(|secret| !read.contains(&secret.to_string()));
    notes.extend(unread.map(|secret| {
        format!(
            "secret `{secret}` is read by no host of locket `{}`",
            locket.name()
        )
    }));
    let unnamed = locket.unnamed()?;
    notes.extend((unnamed.iter()).map(|path| format!("nothing names `{}`", path.display())));
    Ok(notes)
}
