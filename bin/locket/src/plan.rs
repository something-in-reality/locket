//! [`Plan`]: the changes a deploy will make, shown to the person before consent, and the
//! providers' changes it applies after consent.
//!
//! A plan contains the declaration's changes from the one the hosts run, every grant, each
//! provider's plan for the resources the files configure in its accounts, each zone asked only
//! after the declaration is sent ([`Late`]), with what the person consents to it changing, and
//! each store path a builder will build. The plan's [`Display`](fmt::Display) output is what the
//! person reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;
use std::net::IpAddr;

use anyhow::Result;
use bytes::Bytes;
use futures::stream::BoxStream;
use identity::{Root, Seed};
use kernel::{Kernel, Message};
use manifest::{Account, Note, Role};
use schema::Request;
use schema::declaration::{
    Built, Component, Declaration, Forward, Grants, Host, Mode, Platform, Source,
};
use schema::interface::infrastructure::{ACCOUNT, BUCKET, MACHINE};
use schema::provider::{Change, Outcome, Resources, Update, bucket, dns, machine};
use schema::{Interface, Name, Retention};
use serde::Serialize;

use crate::Refusal;
use crate::deploy::{Observed, Prepared};
use crate::line::{Line, Mark, counted};
use crate::operator::{ASK, send};

/// Returns each account in `accounts` whose vendor's component in `command` exports `interface`.
pub(crate) fn accounts(
    command: &BTreeMap<Name, Component>,
    accounts: &BTreeSet<Account>,
    interface: &Interface,
) -> Vec<Account> {
    let exports = |vendor: &Name| {
        (command.get(vendor)).is_some_and(|component| component.instance.world.exports(interface))
    };
    (accounts.iter())
        .filter(|account| exports(&account.vendor))
        .cloned()
        .collect()
}

/// An account's plan for the resources configured in it, or the error its provider returned
/// instead.
#[derive(Debug, Clone)]
pub(crate) struct Planned<S> {
    /// The account.
    pub(crate) asked: Account,
    /// The resources configured in it.
    pub(crate) configured: S,
    /// The provider's plan, or the error it returned instead.
    pub(crate) plan: schema::Result<Vec<Change>>,
}

/// The providers the operator's kernel asks: the kernel, the components it runs, and the
/// accounts the locket configures.
#[derive(Clone, Copy)]
pub(crate) struct Providers<'a> {
    /// The operator's kernel.
    pub(crate) kernel: &'a Kernel,
    /// The components it runs.
    pub(crate) command: &'a BTreeMap<Name, Component>,
    /// Each account the locket configures.
    pub(crate) accounts: &'a BTreeSet<Account>,
}

impl Providers<'_> {
    /// Returns the response of the provider of `asked` to `request`.
    async fn ask<R: Request + Clone>(
        &self,
        asked: &Account,
        request: &R,
    ) -> schema::Result<R::Response> {
        let message = || Message::from(request.clone());
        send(self.kernel, None, &asked.vendor, message, ASK).await
    }

    /// Returns the plan of each account in `configured` for the resources configured in it.
    pub(crate) async fn plan<S: Resources>(
        &self,
        configured: Vec<(Account, S)>,
    ) -> Vec<Planned<S>> {
        let mut plans = Vec::with_capacity(configured.len());
        for (asked, configured) in configured {
            let request = configured.clone().plan(asked.provided());
            let plan = self.ask(&asked, &request).await;
            plans.push(Planned {
                asked,
                configured,
                plan,
            });
        }
        plans
    }

    /// Returns each account in `configured` with the resources configured in it, and each other
    /// account whose vendor's component in the command exports `interface`, with none.
    fn configured<T: Clone>(
        &self,
        interface: &Interface,
        configured: &BTreeMap<Account, Vec<T>>,
    ) -> Vec<(Account, Vec<T>)> {
        let listed = accounts(self.command, self.accounts, interface).into_iter();
        let mut resources: BTreeMap<Account, Vec<T>> =
            listed.map(|asked| (asked, Vec::new())).collect();
        resources.extend(configured.clone());
        resources.into_iter().collect()
    }

    /// Returns the access each bucket's writer needs, for each account in `buckets` that
    /// configures a bucket, and each account whose provider returned an error, with the error.
    async fn access(
        &self,
        buckets: &[(Account, Vec<bucket::Bucket>)],
    ) -> (Vec<bucket::BucketAccess>, Vec<(Account, schema::Error)>) {
        let mut accessed = Vec::new();
        let mut unaccessed = Vec::new();
        for (asked, buckets) in buckets.iter().filter(|(_, buckets)| !buckets.is_empty()) {
            let request = bucket::Access {
                account: asked.provided(),
                buckets: buckets.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(access) => accessed.extend(access),
                Err(error) => unaccessed.push((asked.clone(), error)),
            }
        }
        (accessed, unaccessed)
    }

    /// Returns the addresses of each host whose machine is listed by one of the accounts in
    /// `asked`, and each account whose listing failed, with the error.
    pub(crate) async fn listed<'a>(
        &self,
        asked: impl Iterator<Item = &'a Account>,
    ) -> (BTreeMap<Name, Vec<IpAddr>>, Vec<(Account, schema::Error)>) {
        let mut addresses = BTreeMap::new();
        let mut unlisted = Vec::new();
        for asked in asked {
            let request = machine::Machines {
                account: asked.provided(),
            };
            match self.ask(asked, &request).await {
                Ok(machines) => {
                    let found = machines.into_iter().filter_map(|machine| {
                        let addresses = machine.external.iter().chain(&machine.internal);
                        let addresses = addresses.filter_map(|address| address.parse().ok());
                        Some((machine.host.parse().ok()?, addresses.collect()))
                    });
                    addresses.extend(found);
                }
                Err(error) => unlisted.push((asked.clone(), error)),
            }
        }
        (addresses, unlisted)
    }

    /// Asks the provider of `planned`'s account to plan again and apply `change`, which creates
    /// no machine. Writes the outcome to `out` and returns whether the change was applied.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    pub(crate) async fn apply<S: Resources>(
        &self,
        planned: &Planned<S>,
        change: &Change,
        out: &mut (dyn Write + Send),
    ) -> Result<bool> {
        let Planned {
            asked, configured, ..
        } = planned;
        let request = (configured.clone()).apply(asked.provided(), change.clone());
        let message = || Message::from(request.clone());
        self.applied(asked, change, message, out).await
    }

    /// Asks the provider of `planned`'s account to plan again and apply `change`, which creates
    /// or replaces a machine, with `provision`, sending the image returned by `image` as the
    /// stream of each attempt of the request. Writes the outcome to `out` and returns whether the
    /// change was applied.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    pub(crate) async fn create(
        &self,
        planned: &Planned<Vec<machine::Machine>>,
        change: &Change,
        provision: machine::Provision,
        image: impl Fn() -> BoxStream<'static, schema::Result<Bytes>>,
        out: &mut (dyn Write + Send),
    ) -> Result<bool> {
        let request = machine::Create {
            account: planned.asked.provided(),
            machines: planned.configured.clone(),
            consented: change.clone(),
            provision,
        };
        let message = || Message {
            value: request.clone(),
            streams: vec![image()],
        };
        self.applied(&planned.asked, change, message, out).await
    }

    /// Sends the request of `message` to the provider of the account `asked`, which applies
    /// `change`. Writes the outcome to `out` and returns whether the change was applied.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn applied<R: Request<Response = Outcome>>(
        &self,
        asked: &Account,
        change: &Change,
        message: impl Fn() -> Message<R>,
        out: &mut (dyn Write + Send),
    ) -> Result<bool> {
        let answer = send(self.kernel, None, &asked.vendor, message, ASK).await;
        let (lines, applied) = outcome(asked, change, answer);
        for line in lines {
            writeln!(out, "{line}")?;
        }
        Ok(applied)
    }
}

/// A zone asked for its plan only after the declaration is sent to the hosts: a zone with a name
/// that points at an edge whose addresses are not yet known. The person consents to the records
/// it names, and its plan may create or update those and change nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Late {
    /// The account.
    pub(crate) asked: Account,
    /// The owner names of the records its plan may create or update.
    pub(crate) consented: BTreeSet<String>,
}

impl Late {
    /// Returns each change of `plan` that the person did not consent to: any but creating or
    /// updating a record whose owner name, before the space and its type, is in
    /// [`consented`](Late::consented).
    #[must_use]
    pub(crate) fn unconsented<'a>(&self, plan: &'a [Change]) -> Vec<&'a Change> {
        let named = |name: &str| {
            let owner = name.split_once(' ').map_or(name, |(owner, _)| owner);
            self.consented.contains(owner)
        };
        let consented = |change: &&Change| match change {
            Change::Create(resource) | Change::Update(Update { to: resource, .. }) => {
                named(&resource.name)
            }
            Change::Replace(_) | Change::Delete(_) => false,
        };
        plan.iter().filter(|change| !consented(change)).collect()
    }
}

/// Returns each host's known addresses. Addresses from its machine's provider in `listed` take
/// precedence over those from its kernel's response to the declaration in `answered`, which take
/// precedence over those from its kernel's status in `reported`.
pub(crate) fn addresses(
    reported: &BTreeMap<Name, Vec<IpAddr>>,
    answered: &BTreeMap<Name, Vec<IpAddr>>,
    listed: &BTreeMap<Name, Vec<IpAddr>>,
) -> BTreeMap<Name, Vec<IpAddr>> {
    let layers = [reported, answered, listed].into_iter().flatten();
    let layers = layers.map(|(host, addresses)| (host.clone(), addresses.clone()));
    layers.collect()
}

/// The changes a deploy will make, shown to the person before consent.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    /// The notes from the files, shown to the person.
    pub(crate) notes: Vec<Note>,
    /// The declaration the hosts run; `None` before the locket's first deploy.
    pub(crate) running: Option<Declaration>,
    /// The new declaration.
    pub(crate) declaration: Declaration,
    /// Each machine provider's plan.
    pub(crate) machines: Vec<Planned<Vec<machine::Machine>>>,
    /// Each bucket provider's plan.
    pub(crate) buckets: Vec<Planned<Vec<bucket::Bucket>>>,
    /// Each account whose provider returned an error for its buckets' access, with the error.
    pub(crate) unaccessed: Vec<(Account, schema::Error)>,
    /// Each DNS provider's plan, one per zone.
    pub(crate) records: Vec<Planned<Vec<dns::Record>>>,
    /// Each zone with a name that points at an edge whose addresses are not yet known, asked
    /// once the hosts have received the declaration and their addresses are known.
    pub(crate) late_records: Vec<Late>,
    /// Each account's plan.
    pub(crate) accounts: Vec<Planned<()>>,
    /// Each account whose machines could not be listed, with the error.
    pub(crate) unlisted: Vec<(Account, schema::Error)>,
}

impl Plan {
    /// Returns the plan for the files `prepared` and the state `observed`, with the root key
    /// `root`, asking each provider through `providers`, except each zone that is [`Late`]: one
    /// with a name that points at an edge whose machine the plan creates or whose addresses are
    /// not known.
    ///
    /// # Errors
    ///
    /// Returns the refusal of [`first`] before any provider is asked, and [`Refusal::Manifest`]
    /// if the hostnames' records are rejected, or the buckets' access does not complete the
    /// declaration.
    pub(crate) async fn ask(
        providers: Providers<'_>,
        root: &Seed<Root>,
        observed: &Observed,
        prepared: &Prepared,
    ) -> Result<Plan, Refusal> {
        first(
            observed.declaration(),
            &observed.serials,
            &prepared.directory.locket,
        )?;
        moved(observed.declaration(), &prepared.directory.locket)?;
        let declared = &prepared.declared;
        let machines = providers
            .plan(providers.configured(&MACHINE, &declared.machines))
            .await;
        let (listed, unlisted) = providers
            .listed(machines.iter().map(|planned| &planned.asked))
            .await;
        let addresses = addresses(&observed.addresses(), &BTreeMap::new(), &listed);
        let unaddressed = (declared.hosts())
            .filter(|host| addresses.get(*host).is_none_or(Vec::is_empty))
            .cloned();
        let awaited: BTreeSet<Name> = creates(&machines).into_keys().chain(unaddressed).collect();
        let addressed =
            (prepared.manifest().records(&addresses, &awaited)).map_err(Refusal::Manifest)?;
        let pending = |zone: &Account| -> Vec<String> {
            let pending = addressed.pending.iter();
            let pending = pending
                .filter(|pending| pending.vendor == zone.vendor && pending.account == zone.name);
            pending.map(|pending| pending.name.to_string()).collect()
        };
        let (late_records, ready): (Vec<_>, Vec<_>) = (addressed.records.clone())
            .into_iter()
            .partition(|(zone, _)| !pending(zone).is_empty());
        let late_records = late_records.into_iter().map(|(asked, records)| {
            let names = pending(&asked).into_iter();
            let names = names.chain(records.into_iter().map(|record| record.name));
            Late {
                consented: names.collect(),
                asked,
            }
        });
        let records = providers.plan(ready).await;
        let configured = providers.configured(&BUCKET, &declared.buckets);
        let (accessed, unaccessed) = providers.access(&configured).await;
        let buckets = providers.plan(configured).await;
        let mut declaration = (declared.declaration(root, &accessed)).map_err(Refusal::Manifest)?;
        declaration.serial = (observed.declaration()).map_or(1, |running| running.serial + 1);
        let accounted = accounts(providers.command, providers.accounts, &ACCOUNT);
        let accounts = providers
            .plan(accounted.into_iter().map(|asked| (asked, ())).collect())
            .await;
        Ok(Plan {
            notes: declared.notes.clone(),
            running: observed.declaration().cloned(),
            declaration,
            machines,
            buckets,
            unaccessed,
            records,
            late_records: late_records.collect(),
            accounts,
            unlisted,
        })
    }

    /// Returns each host whose machine the plan creates or replaces, with its account and the
    /// change that creates it.
    #[must_use]
    pub(crate) fn creates(&self) -> BTreeMap<Name, (&Account, &Change)> {
        creates(&self.machines)
    }

    /// Returns the platform of the host whose machine `change` creates, which is the platform of
    /// the image sent with the change; the files give a provider's machine only to a NixOS host.
    /// Returns `None` if the change creates no host's machine.
    #[must_use]
    pub(crate) fn image(&self, change: &Change) -> Option<Platform> {
        let host = self.declaration.hosts.get(&created(change)?)?;
        Some(host.platform)
    }

    /// Returns whether the declaration differs from the one the hosts run, ignoring the serial.
    #[must_use]
    pub(crate) fn declares(&self) -> bool {
        !self
            .running
            .as_ref()
            .is_some_and(|running| same(running, &self.declaration))
    }

    /// Returns whether the plan changes anything: the declaration, or a provider's account now
    /// or after the declaration is sent.
    #[must_use]
    pub(crate) fn changes(&self) -> bool {
        let planned =
            |plan: &schema::Result<Vec<Change>>| plan.as_ref().is_ok_and(|c| !c.is_empty());
        self.declares()
            || self.machines.iter().any(|planned_| planned(&planned_.plan))
            || self.buckets.iter().any(|planned_| planned(&planned_.plan))
            || self.records.iter().any(|planned_| planned(&planned_.plan))
            || self.accounts.iter().any(|planned_| planned(&planned_.plan))
            || (self.late_records.iter()).any(|late| !late.consented.is_empty())
    }

    /// Returns whether a provider failed to return a plan, a bucket access, or a list of its
    /// machines.
    #[must_use]
    pub(crate) fn failed(&self) -> bool {
        let failed = |plan: &schema::Result<Vec<Change>>| plan.is_err();
        !self.unlisted.is_empty()
            || !self.unaccessed.is_empty()
            || self.machines.iter().any(|planned| failed(&planned.plan))
            || self.buckets.iter().any(|planned| failed(&planned.plan))
            || self.records.iter().any(|planned| failed(&planned.plan))
            || self.accounts.iter().any(|planned| failed(&planned.plan))
    }

    /// Returns the confirmation question for the plan, naming each machine it deletes or
    /// replaces.
    #[must_use]
    pub(crate) fn question(&self) -> String {
        let deleted: Vec<String> = self
            .machines
            .iter()
            .filter_map(|planned| planned.plan.as_ref().ok())
            .flatten()
            .filter_map(|change| match change {
                Change::Delete(resource) | Change::Replace(Update { from: resource, .. }) => {
                    Some(format!("`{}`", resource.name))
                }
                Change::Create(_) | Change::Update(_) => None,
            })
            .collect();
        match deleted.as_slice() {
            [] => "apply these changes?".to_owned(),
            deleted => format!(
                "apply these changes and delete the machines {}?",
                deleted.join(", ")
            ),
        }
    }
}

impl fmt::Display for Plan {
    /// Writes the plan, one item per line: the notes from the files, a warning for each
    /// component newly granted `unsafe`, the declaration's changes and every grant, each
    /// provider's changes or its error, each late zone with what it may create or update, and
    /// each store path a builder will build.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut lines: Vec<Line> = self
            .notes
            .iter()
            .map(|note| Line::warning(note.to_string()))
            .collect();
        lines.extend(unsafe_granted(self.running.as_ref(), &self.declaration));
        lines.extend(changes(self.running.as_ref(), &self.declaration));
        lines.extend(self.unlisted.iter().map(|(asked, error)| {
            Line::error(format!("failed to list machines in {asked}: {error}"))
        }));
        lines.extend(self.unaccessed.iter().map(|(asked, error)| {
            Line::error(format!("failed to get bucket access in {asked}: {error}"))
        }));
        lines.extend(self.machines.iter().flat_map(planned));
        lines.extend(self.buckets.iter().flat_map(planned));
        lines.extend(self.records.iter().flat_map(planned));
        lines.extend(self.accounts.iter().flat_map(planned));
        let late = self.late_records.iter();
        lines.extend(late.filter(|late| !late.consented.is_empty()).map(|late| {
            let names: Vec<&str> = late.consented.iter().map(String::as_str).collect();
            let text = format!(
                "{}: {} (planned after the hosts receive the declaration)",
                late.asked,
                names.join(", ")
            );
            Line::change(Mark::New, text)
        }));
        lines.extend(builds(self.running.as_ref(), &self.declaration));
        for line in lines {
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

/// Returns a line for each change in `planned`, or one line with its provider's error.
pub(crate) fn planned<S>(planned: &Planned<S>) -> Vec<Line> {
    let account = planned.asked.to_string();
    match &planned.plan {
        Ok(changes) => changes
            .iter()
            .map(|change| {
                let (mark, subject) = match change {
                    Change::Create(resource) => (Mark::New, resource.to_string()),
                    Change::Update(update) => {
                        (Mark::Change, format!("{} -> {}", update.from, update.to))
                    }
                    Change::Replace(update) => {
                        (Mark::Replace, format!("{} -> {}", update.from, update.to))
                    }
                    Change::Delete(resource) => (Mark::Remove, resource.to_string()),
                };
                Line::change(mark, format!("{account}: {subject}"))
            })
            .collect(),
        Err(error) => vec![Line::error(format!("failed to plan {account}: {error}"))],
    }
}

/// Returns the lines printed after the provider of the account `asked` answers `answer` to
/// `change`, and whether the change was applied: a status line, or an error. A change the
/// provider left because the account changed since the plan is an error, with help to deploy
/// again.
fn outcome(asked: &Account, change: &Change, answer: schema::Result<Outcome>) -> (Vec<Line>, bool) {
    match answer {
        Ok(Outcome::Applied) => {
            let resource = change.resource();
            let verb = match change {
                Change::Create(_) => "Created",
                Change::Update(_) => "Updated",
                Change::Replace(_) => "Replaced",
                Change::Delete(_) => "Deleted",
            };
            let subject = format!("{} {} in {asked}", resource.kind, resource.name);
            (vec![Line::status(verb, subject)], true)
        }
        Ok(Outcome::Left(reason)) => {
            let again = Line::help("run `locket deploy` again");
            (vec![unapplied(asked, change, &reason), again], false)
        }
        Err(error) => (vec![unapplied(asked, change, &error)], false),
    }
}

/// Returns the error line for `change` in the account `asked`, which was not applied because of
/// `error`.
pub(crate) fn unapplied(asked: &Account, change: &Change, error: &dyn fmt::Display) -> Line {
    let verb = match change {
        Change::Create(_) => "create",
        Change::Update(_) => "update",
        Change::Replace(_) => "replace",
        Change::Delete(_) => "delete",
    };
    let resource = change.resource();
    let (kind, name) = (&resource.kind, &resource.name);
    Line::error(format!(
        "failed to {verb} {kind} {name} in {asked}: {error}"
    ))
}

/// Checks that a deploy can start the database. With no `running` declaration, on the locket's
/// first deploy, the database begins only once its host and every replica respond, and a guest
/// is created only when its Mac switches, which needs the database. So each guest of `locket`
/// that is the database's host or a replica must be among the hosts that `responded`.
///
/// # Errors
///
/// Returns [`Refusal::Uncreated`] for a guest that is the database's host or a replica and did
/// not respond, if no declaration runs.
pub(crate) fn first(
    running: Option<&Declaration>,
    responded: &BTreeMap<Name, Option<u64>>,
    locket: &manifest::Locket,
) -> Result<(), Refusal> {
    if running.is_some() {
        return Ok(());
    }
    for (host, configured) in &locket.hosts {
        let member = [Role::Database, Role::Replica]
            .iter()
            .any(|role| configured.roles.contains(role));
        if let Some(mac) = mac(locket, host)
            && member
            && !responded.contains_key(host)
        {
            return Err(Refusal::Uncreated {
                guest: host.clone(),
                mac: mac.clone(),
            });
        }
    }
    Ok(())
}

/// Checks that a deploy keeps the database's one history: the database's host of `locket` is
/// the `running` declaration's or one of its replicas, whose store follows the primary's. Any
/// other host holds none of the primary's events, or another history.
///
/// # Errors
///
/// Returns [`Refusal::Unreplicated`] for a database's host that is neither, if a declaration
/// runs.
pub(crate) fn moved(
    running: Option<&Declaration>,
    locket: &manifest::Locket,
) -> Result<(), Refusal> {
    let Some(running) = running else {
        return Ok(());
    };
    let moved = locket
        .with(Role::Database)
        .find(|host| **host != running.database && !running.replicas.contains(host));
    match moved {
        Some(host) => Err(Refusal::Unreplicated {
            from: running.database.clone(),
            to: host.clone(),
        }),
        None => Ok(()),
    }
}

/// Returns the Mac whose guest `host` of `locket` is, or `None` for a host that is not a guest.
pub(crate) fn mac<'l>(locket: &'l manifest::Locket, host: &Name) -> Option<&'l Name> {
    locket
        .hosts
        .get(host)?
        .guest
        .as_ref()
        .map(|guest| &guest.host)
}

/// Returns each host whose machine one of `machines` creates or replaces, with its account and
/// the change that creates it.
pub(crate) fn creates(
    machines: &[Planned<Vec<machine::Machine>>],
) -> BTreeMap<Name, (&Account, &Change)> {
    let planned =
        (machines.iter()).filter_map(|planned| Some((&planned.asked, planned.plan.as_ref().ok()?)));
    let created = planned.flat_map(|(asked, changes)| {
        (changes.iter()).filter_map(move |change| Some((created(change)?, (asked, change))))
    });
    created.collect()
}

/// Returns the host whose machine `change` creates or replaces.
pub(crate) fn created(change: &Change) -> Option<Name> {
    match change {
        Change::Create(resource) | Change::Replace(Update { to: resource, .. }) => {
            resource.name.parse().ok()
        }
        Change::Update(_) | Change::Delete(_) => None,
    }
}

/// Returns whether `a` and `b` are equal, ignoring their serials.
fn same(a: &Declaration, b: &Declaration) -> bool {
    Declaration {
        serial: b.serial,
        ..a.clone()
    } == *b
}

/// Returns a line for each store path in `declaration` that a builder builds and `running` does
/// not contain: each host's system and each app's output, with the derivation and its platform.
fn builds(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let outputs = |declaration: &Declaration| -> BTreeMap<String, Built> {
        let systems = (declaration.hosts.iter())
            .filter_map(|(name, host)| Some((format!("system for {name}"), host.system.clone()?)));
        let apps = (declaration.components.iter()).filter_map(|(name, component)| match &component
            .instance
            .source
        {
            Source::Store(built) => Some((format!("app {name}"), built.clone())),
            Source::Native | Source::Release => None,
        });
        systems.chain(apps).collect()
    };
    let existing: BTreeSet<Built> = running
        .map(outputs)
        .unwrap_or_default()
        .into_values()
        .collect();
    outputs(declaration)
        .into_iter()
        .filter(|(_, built)| !existing.contains(built))
        .map(|(of, built)| {
            let derivation = &built.derivation;
            Line::change(
                Mark::New,
                format!("build {of}: {} on {}", derivation.path, derivation.platform),
            )
        })
        .collect()
}

/// Returns the changes from `running`, the declaration the hosts run (if any), to `declaration`,
/// as one diff of their [`parts`]: each part added, with its text; removed; or changed, with the
/// fields that differ, or its new text if it has none. Every grant is shown; the other unchanged
/// parts are counted by kind. Serials are not compared.
fn changes(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let (old, new) = (running.map(parts).unwrap_or_default(), parts(declaration));
    let keys: BTreeSet<&(Kind, String)> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    let mut unchanged = BTreeMap::<Kind, usize>::new();
    for key @ (kind, name) in keys {
        let label = kind
            .noun()
            .map_or_else(|| name.clone(), |noun| format!("{noun} {name}"));
        let line = match (old.get(key), new.get(key)) {
            (None, Some(new)) => Line::change(Mark::New, format!("{label}: {}", new.text)),
            (Some(_), None) => Line::change(Mark::Remove, label),
            (Some(was), Some(new)) if was != new => {
                let differ: Vec<&str> = (new.fields.iter())
                    .filter(|(field, value)| was.fields.get(*field) != Some(*value))
                    .map(|(field, _)| field.as_str())
                    .collect();
                let text = if differ.is_empty() {
                    new.text.clone()
                } else {
                    differ.join(", ")
                };
                Line::change(Mark::Change, format!("{label}: {text}"))
            }
            (_, Some(same)) if *kind == Kind::Grants => {
                Line::change(Mark::Same, format!("{label}: {}", same.text))
            }
            _ => {
                *unchanged.entry(*kind).or_default() += 1;
                continue;
            }
        };
        lines.push(line);
    }
    for (kind, count) in unchanged {
        if let Some(noun) = kind.noun() {
            let text = format!("{} unchanged", counted(count, noun));
            lines.push(Line::change(Mark::Same, text));
        }
    }
    lines
}

/// Returns a warning for each component that `declaration` grants `unsafe` and `running`, the
/// declaration the hosts run (if any), does not.
fn unsafe_granted(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let granted = |name: &Name| {
        let component = running.and_then(|running| running.components.get(name));
        component.is_some_and(|component| component.instance.grants.r#unsafe)
    };
    (declaration.components.iter())
        .filter(|(name, component)| component.instance.grants.r#unsafe && !granted(name))
        .map(|(name, _)| {
            Line::warning(format!(
                "`{name}` is granted `unsafe`: it can do anything its hosts can"
            ))
        })
        .collect()
}

/// A kind of part of a declaration, in the order a plan shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Host,
    Component,
    Topic,
    /// The hosts of a role, or where bodies are kept.
    Role,
    Hostname,
    Grants,
}

impl Kind {
    /// Returns the noun that names a part of this kind before its name, and counts the unchanged
    /// ones, or `None` for a role, which is named alone and not counted.
    fn noun(self) -> Option<&'static str> {
        match self {
            Kind::Host => Some("host"),
            Kind::Component => Some("component"),
            Kind::Topic => Some("topic"),
            Kind::Role => None,
            Kind::Hostname => Some("hostname"),
            Kind::Grants => Some("grants"),
        }
    }
}

/// A part of a declaration as a plan shows it: the text a person reads, and, for a host or a
/// component, its fields by name, so that a change names the fields that differ.
#[derive(Debug, PartialEq)]
struct Part {
    text: String,
    fields: serde_json::Map<String, serde_json::Value>,
}

impl Part {
    /// Returns a part that is shown as `text` and has no fields.
    fn text(text: String) -> Part {
        Part {
            text,
            fields: serde_json::Map::new(),
        }
    }
}

/// Returns each part of `declaration` that a plan shows, by kind and name: each host, component
/// and topic; the hosts of each role that has any, and where bodies are kept; each hostname a
/// host serves, named with its host; and the grants of each WebAssembly component.
fn parts(declaration: &Declaration) -> BTreeMap<(Kind, String), Part> {
    let mut parts = BTreeMap::new();
    for (name, host) in &declaration.hosts {
        let part = Part {
            text: host_summary(host),
            fields: fields(host),
        };
        parts.insert((Kind::Host, name.to_string()), part);
        for (hostname, ports) in &host.serve {
            let served = format!("{hostname} on {name}");
            parts.insert((Kind::Hostname, served), Part::text(forwards(ports)));
        }
    }
    for (name, component) in &declaration.components {
        let mut named = fields(component);
        named.remove("instance");
        named.extend(fields(&component.instance));
        let part = Part {
            text: placement(component),
            fields: named,
        };
        parts.insert((Kind::Component, name.to_string()), part);
        if component.instance.source != Source::Native {
            let grants = Part::text(reached(&component.instance.grants));
            parts.insert((Kind::Grants, name.to_string()), grants);
        }
    }
    for (topic, kept) in &declaration.topics {
        parts.insert(
            (Kind::Topic, topic.to_string()),
            Part::text(retention(kept)),
        );
    }
    let named = |hosts: &[Name]| hosts.iter().map(ToString::to_string).collect::<Vec<_>>();
    let builders = (declaration.builders.iter()).map(ToString::to_string);
    let roles = [
        ("database", vec![declaration.database.to_string()]),
        ("replicas", named(&declaration.replicas)),
        ("builders", builders.collect()),
        ("edges", named(&declaration.edges)),
    ];
    for (role, hosts) in roles.into_iter().filter(|(_, hosts)| !hosts.is_empty()) {
        parts.insert((Kind::Role, role.to_owned()), Part::text(hosts.join(", ")));
    }
    let bucket = declaration.bucket.as_ref();
    let bodies = bucket.map_or("each member's disk", |bucket| bucket.url.as_str());
    parts.insert(
        (Kind::Role, "bodies".to_owned()),
        Part::text(bodies.to_owned()),
    );
    parts
}

/// Returns the fields of `value` by name, or none if it is not a struct.
///
/// # Panics
///
/// Panics if `value` does not serialize to JSON, which only a map whose keys are not strings or
/// numbers causes.
fn fields(value: &impl Serialize) -> serde_json::Map<String, serde_json::Value> {
    let value = serde_json::to_value(value).expect("a declaration's maps are keyed by names");
    match value {
        serde_json::Value::Object(fields) => fields,
        _ => serde_json::Map::new(),
    }
}

/// Returns each public port of a hostname mapped to the host's port, with where TLS ends, and
/// `proxy` where a PROXY header comes first: `25 → 10025 raw proxy, 993 → 1993 terminate proxy`.
fn forwards(ports: &BTreeMap<u16, Forward>) -> String {
    let forward = |(port, to): (&u16, &Forward)| {
        let proxy = if to.proxy { " proxy" } else { "" };
        format!("{port} → {} {}{proxy}", to.port, to.tls)
    };
    ports.iter().map(forward).collect::<Vec<_>>().join(", ")
}

/// Returns a new host's platform, and the provider, account and settings of its machine.
fn host_summary(host: &Host) -> String {
    let platform = host.platform.as_str();
    let Some(machine) = &host.machine else {
        return platform.to_owned();
    };
    let (provider, account) = (&machine.provider, &machine.account);
    format!("{platform} on {provider} {account} {}", machine.settings)
}

/// Returns where a new component runs: on its hosts, and at the operator's site.
fn placement(component: &Component) -> String {
    let hosts = (!component.hosts.is_empty()).then(|| format!("on {}", component.hosts.join(", ")));
    let operator = component.operator.then_some("at the operator's site");
    match (hosts, operator) {
        (Some(hosts), Some(operator)) => format!("{hosts} and {operator}"),
        (Some(hosts), None) => hosts,
        (None, Some(operator)) => operator.to_owned(),
        (None, None) => "on no host".to_owned(),
    }
}

/// Returns a topic's retention as display text.
fn retention(retention: &Retention) -> String {
    match retention {
        Retention::Forever => "kept forever".to_owned(),
        Retention::Compact => "compacted to the newest event per key".to_owned(),
        Retention::Period(seconds) => format!("kept {} days", seconds / (24 * 60 * 60)),
    }
}

/// Returns `grants` as a list of each kind of grant and its values, or `none` if it is empty.
fn reached(grants: &Grants) -> String {
    let mode = |mode: &Mode| match mode {
        Mode::Read => "read",
        Mode::Write => "write",
    };
    let listed = |items: Vec<String>| items.join(", ");
    let mut parts = Vec::new();
    if grants.r#unsafe {
        parts.push("unsafe".to_owned());
    }
    if grants.state {
        parts.push("state".to_owned());
    }
    if grants.sockets {
        parts.push("sockets".to_owned());
    }
    if !grants.http.is_empty() {
        let authorities = grants.http.iter().map(ToString::to_string);
        parts.push(format!("http {}", listed(authorities.collect())));
    }
    if !grants.topics.is_empty() {
        let topics = grants
            .topics
            .iter()
            .map(|(topic, how)| format!("{topic} {}", mode(how)));
        parts.push(format!("topics {}", listed(topics.collect())));
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};
    use std::net::IpAddr;

    use manifest::Account;
    use schema::Name;
    use schema::declaration::{Builder, Grants, Platform};
    use schema::kernel::Status;
    use schema::provider::{Change, Outcome, Resource, Update};
    use schema::test::{CLOUD, GUEST, LAPTOP, SITE, cache_key};
    use serde_json::json;

    use super::{Late, addresses, changes, first, moved, outcome, reached, unsafe_granted};
    use crate::Refusal;
    use crate::deploy::Observed;
    use crate::line::{Line, Mark};

    #[test]
    fn a_plan_that_grants_unsafe_warns() {
        let running = schema::test::declaration();
        let mut declaration = running.clone();
        let site = declaration.components.get_mut(&SITE).expect("site");
        site.instance.grants.r#unsafe = true;
        let warned = Line::warning("`site` is granted `unsafe`: it can do anything its hosts can");
        assert_eq!(unsafe_granted(Some(&running), &declaration), [warned]);
        assert_eq!(unsafe_granted(Some(&declaration), &declaration), Vec::new());
    }

    #[test]
    fn a_plan_shows_unsafe_before_every_other_grant() {
        let grants = Grants {
            r#unsafe: true,
            state: true,
            http: vec!["api.github.com".parse().expect("an authority")],
            ..Grants::default()
        };
        let shown = "unsafe; state; http api.github.com";
        assert_eq!(reached(&grants), shown);
    }

    #[test]
    fn the_declarations_diff_names_each_changed_field_and_part() {
        let running = schema::test::declaration();
        let mut declaration = running.clone();
        let guest = declaration.hosts.get_mut(&GUEST).expect("guest");
        guest.system = None;
        declaration.builders = vec![Builder {
            host: LAPTOP,
            platforms: BTreeSet::from([Platform::Aarch64Darwin]),
            key: cache_key(&LAPTOP),
        }];
        let lines = changes(Some(&running), &declaration);
        let changed: Vec<&Line> = (lines.iter())
            .filter(|line| !matches!(line, Line::Change(Mark::Same, _)))
            .collect();
        let expected = [
            Line::change(Mark::Change, "host guest: system"),
            Line::change(Mark::Change, "builders: laptop (aarch64-darwin)"),
        ];
        assert_eq!(changed, expected.iter().collect::<Vec<_>>());
    }

    #[test]
    fn a_late_plan_creates_or_updates_only_what_was_consented() {
        let late = Late {
            asked: Account {
                vendor: Name::from_static("cloudflare"),
                name: "example.org".to_owned(),
                settings: "{}".to_owned(),
            },
            consented: BTreeSet::from(["www.example.org".to_owned()]),
        };
        let record = |name: &str| Resource {
            kind: "record".to_owned(),
            name: name.to_owned(),
            state: "192.0.2.1".to_owned(),
        };
        let created = Change::Create(record("www.example.org A"));
        let other = Change::Create(record("mail.example.org A"));
        let updated = Change::Update(Update {
            from: record("www.example.org AAAA"),
            to: record("www.example.org AAAA"),
        });
        let deleted = Change::Delete(record("www.example.org A"));
        let plan = [created, other.clone(), updated, deleted.clone()];
        assert_eq!(late.unconsented(&plan), [&other, &deleted]);
    }

    #[test]
    fn a_change_the_provider_left_fails_with_help_to_deploy_again() {
        let zone = Account {
            vendor: Name::from_static("cloudflare"),
            name: "example.org".to_owned(),
            settings: "{}".to_owned(),
        };
        let created = Change::Create(Resource {
            kind: "record".to_owned(),
            name: "www.example.org A".to_owned(),
            state: "192.0.2.1".to_owned(),
        });
        let left = Outcome::Left("the account changed since the plan was approved".to_owned());
        let lines = [
            Line::error(
                "failed to create record www.example.org A in cloudflare example.org: the account \
                 changed since the plan was approved",
            ),
            Line::help("run `locket deploy` again"),
        ];
        assert_eq!(outcome(&zone, &created, Ok(left)), (lines.to_vec(), false));
    }

    #[test]
    fn a_hosts_addresses_are_its_providers_listing_over_its_hands_answer_over_its_status() {
        let declaration = schema::test::declaration();
        let status = |host: &Name, address: &str| -> (Name, Status) {
            let address: IpAddr = address.parse().expect("an address");
            let status = Status {
                addresses: BTreeSet::from([address]),
                ..schema::test::status(&declaration, host)
            };
            (host.clone(), status)
        };
        let observed = Observed {
            running: None,
            serials: BTreeMap::new(),
            statuses: BTreeMap::from([
                status(&CLOUD, "203.0.113.7"),
                status(&GUEST, "2001:db8::2"),
                status(&LAPTOP, "198.51.100.3"),
            ]),
            rejected: false,
        };
        let ip = |address: &str| -> IpAddr { address.parse().expect("an address") };
        let answered = BTreeMap::from([
            (CLOUD, vec![ip("203.0.113.8")]),
            (GUEST, vec![ip("2001:db8::3")]),
        ]);
        let listed = BTreeMap::from([(CLOUD, vec![ip("203.0.113.9")])]);
        let expected = BTreeMap::from([
            (CLOUD, vec![ip("203.0.113.9")]),
            (GUEST, vec![ip("2001:db8::3")]),
            (LAPTOP, vec![ip("198.51.100.3")]),
        ]);
        let addresses = addresses(&observed.addresses(), &answered, &listed);
        assert_eq!(addresses, expected);
    }

    #[test]
    fn a_first_deploy_is_refused_while_a_guest_of_the_database_does_not_respond() {
        let mut locket = manifest::test::locket();
        let host = locket.hosts.get_mut(&GUEST).expect("a Linux host");
        host.roles.insert(manifest::Role::Replica);
        host.guest = Some(manifest::test::guest(
            json!({ "host": "laptop", "memory": "4GiB", "disk": "20GiB" }),
        ));
        let running = schema::test::declaration();
        let responded = BTreeMap::from([(GUEST, None)]);
        assert_matches!(
            first(None, &BTreeMap::new(), &locket),
            Err(Refusal::Uncreated { guest, mac }) if guest == GUEST && mac == LAPTOP
        );
        assert_matches!(first(None, &responded, &locket), Ok(()));
        assert_matches!(first(Some(&running), &BTreeMap::new(), &locket), Ok(()));
        let unguested = manifest::test::locket();
        assert_matches!(first(None, &BTreeMap::new(), &unguested), Ok(()));
    }

    #[test]
    fn a_deploy_that_moves_the_database_to_a_host_that_is_not_its_replica_is_refused() {
        let mut running = schema::test::declaration();
        let mut locket = manifest::test::locket();
        let cloud = locket.hosts.get_mut(&CLOUD).expect("the database's host");
        cloud.roles.remove(&manifest::Role::Database);
        let guest = locket.hosts.get_mut(&GUEST).expect("a Linux host");
        guest.roles.insert(manifest::Role::Database);
        assert_matches!(
            moved(Some(&running), &locket),
            Err(Refusal::Unreplicated { from, to }) if from == CLOUD && to == GUEST
        );
        assert_matches!(moved(None, &locket), Ok(()));
        assert_matches!(moved(Some(&running), &manifest::test::locket()), Ok(()));
        running.replicas.push(GUEST);
        assert_matches!(moved(Some(&running), &locket), Ok(()));
    }
}
