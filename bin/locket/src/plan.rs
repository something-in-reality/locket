//! [`Plan`]: what a deploy changes, as a person reads it before consent, and the providers'
//! changes it applies on consent.
//!
//! A plan is the declaration's changes from the one the hosts run, every grant, each provider's
//! plan of what the files state of its accounts, the hostnames whose records wait for a machine
//! to be made or a host to be handed the declaration, each store path a builder makes, and the
//! Mac brought in. A machine provider whose host holds no declaration is not asked before
//! consent: what the declaration states of its account is the consent, and it is
//! [`Awaiting`] the hand of its host. Its [`Display`](fmt::Display) is what a person reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;

use anyhow::Result;
use bytes::Bytes;
use futures::stream::BoxStream;
use kernel::{Kernel, Message};
use manifest::{Addressed, Class, Manifest, Note, Pending};
use schema::declaration::{Built, Component, Declaration, Grants, Host, Mode, Platform, Source};
use schema::interface::{ACCOUNT, BUCKET, MACHINE};
use schema::native::Request;
use schema::provider::{self as providers, Change, Outcome, Stated, Update, bucket, dns, machine};
use schema::{Hostname, Name, Retention};
use serde::Deserialize as _;

use crate::line::{Line, Mark, counted};
use crate::operator::{ASK, ask, send};

/// A provider's account, as the command asks it: the vendor's component, and the account.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Asked {
    /// The vendor, whose provider is the component of its name.
    pub(crate) provider: Name,
    /// The account, with its file's text.
    pub(crate) account: providers::Account,
}

impl fmt::Display for Asked {
    /// Writes the vendor and the account: `cloudflare example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.provider, self.account.name)
    }
}

/// Returns each account of `accounts`, each vendor's files by account, whose vendor's component
/// of `command` exports `interface`, with its file's text.
pub(crate) fn accounts(
    command: &BTreeMap<Name, Component>,
    accounts: &BTreeMap<Name, BTreeMap<String, String>>,
    interface: &str,
) -> Vec<Asked> {
    let exports = |vendor: &Name| {
        (command.get(vendor)).is_some_and(|component| {
            component
                .world
                .exports
                .iter()
                .any(|export| export == interface)
        })
    };
    accounts
        .iter()
        .filter(|(vendor, _)| exports(vendor))
        .flat_map(|(vendor, files)| {
            files.iter().map(|(name, file)| Asked {
                provider: vendor.clone(),
                account: providers::Account {
                    name: name.clone(),
                    file: file.clone(),
                },
            })
        })
        .collect()
}

/// An account's plan of what is stated of it, or why its provider answered none.
#[derive(Debug, Clone)]
pub(crate) struct Planned<S> {
    /// The account.
    pub(crate) asked: Asked,
    /// What is stated of it.
    pub(crate) stated: S,
    /// Its provider's plan, or why it answered none.
    pub(crate) plan: schema::Result<Vec<Change>>,
}

/// The providers the operator's kernel asks: its kernel, the components it runs, and the
/// accounts the files state.
#[derive(Clone, Copy)]
pub(crate) struct Providers<'a> {
    /// The operator's kernel.
    pub(crate) kernel: &'a Kernel,
    /// The components it runs.
    pub(crate) command: &'a BTreeMap<Name, Component>,
    /// Each vendor's accounts, each account's file by its name.
    pub(crate) accounts: &'a BTreeMap<Name, BTreeMap<String, String>>,
}

impl Providers<'_> {
    /// Returns the host whose component is the provider of `asked`: none where the command's own
    /// kernel runs it, or else the host its account names.
    fn host(&self, asked: &Asked) -> Option<Name> {
        if self.command.contains_key(&asked.provider) {
            None
        } else {
            asked.account.name.parse::<Name>().ok()
        }
    }

    /// Returns the answer of the provider of `asked` to `request`.
    async fn ask<R: Request + Clone>(
        &self,
        asked: &Asked,
        request: &R,
    ) -> schema::Result<R::Response> {
        let host = self.host(asked);
        ask(self.kernel, host.as_ref(), &asked.provider, request, ASK).await
    }

    /// Returns the plan of each account of `stated` of what is stated of it.
    pub(crate) async fn plan<S: Stated>(&self, stated: Vec<(Asked, S)>) -> Vec<Planned<S>> {
        let mut plans = Vec::with_capacity(stated.len());
        for (asked, stated) in stated {
            let request = stated.clone().plan(asked.account.clone());
            let plan = self.ask(&asked, &request).await;
            plans.push(Planned {
                asked,
                stated,
                plan,
            });
        }
        plans
    }

    /// Returns the account of `provider` named `account`, with its file's text.
    fn asked(&self, provider: &Name, account: &str) -> Asked {
        let file = (self.accounts.get(provider)).and_then(|files| files.get(account));
        Asked {
            provider: provider.clone(),
            account: providers::Account {
                name: account.to_owned(),
                file: file.cloned().unwrap_or_default(),
            },
        }
    }

    /// Returns each account of a machine provider, with the machines `machines` states of it:
    /// each account of each vendor whose component of the command exports
    /// `locket:machine/provider`, and each account `machines` names.
    fn machines(
        &self,
        machines: &BTreeMap<Name, BTreeMap<String, Vec<machine::Machine>>>,
    ) -> Vec<(Asked, Vec<machine::Machine>)> {
        let listed = accounts(self.command, self.accounts, MACHINE).into_iter();
        let mut stated: BTreeMap<Asked, Vec<machine::Machine>> =
            listed.map(|asked| (asked, Vec::new())).collect();
        for (provider, held) in machines {
            for (account, machines) in held {
                let asked = self.asked(provider, account);
                stated
                    .entry(asked)
                    .or_default()
                    .extend(machines.iter().cloned());
            }
        }
        stated.into_iter().collect()
    }

    /// Returns each account of a bucket provider, with the buckets `buckets` states of it: each
    /// account of each vendor whose component of the command exports `locket:bucket/provider`,
    /// and each account `buckets` names.
    fn buckets(
        &self,
        buckets: &BTreeMap<Name, BTreeMap<String, Vec<bucket::Bucket>>>,
    ) -> Vec<(Asked, Vec<bucket::Bucket>)> {
        let listed = accounts(self.command, self.accounts, BUCKET).into_iter();
        let mut stated: BTreeMap<Asked, Vec<bucket::Bucket>> =
            listed.map(|asked| (asked, Vec::new())).collect();
        for (provider, held) in buckets {
            for (account, buckets) in held {
                let asked = self.asked(provider, account);
                stated
                    .entry(asked)
                    .or_default()
                    .extend(buckets.iter().cloned());
            }
        }
        stated.into_iter().collect()
    }

    /// Returns what each bucket's writer needs to write it, of each account of `buckets` that
    /// states one, and each account whose provider answered none, with why.
    async fn access(
        &self,
        buckets: &[(Asked, Vec<bucket::Bucket>)],
    ) -> (Vec<bucket::BucketAccess>, Vec<(Asked, schema::Error)>) {
        let mut accessed = Vec::new();
        let mut unaccessed = Vec::new();
        for (asked, buckets) in buckets.iter().filter(|(_, buckets)| !buckets.is_empty()) {
            let request = bucket::Access {
                account: asked.account.clone(),
                buckets: buckets.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(access) => accessed.extend(access),
                Err(error) => unaccessed.push((asked.clone(), error)),
            }
        }
        (accessed, unaccessed)
    }

    /// Returns each zone of `addressed` with the records it holds for it.
    pub(crate) fn zones(&self, addressed: &Addressed) -> Vec<(Asked, Vec<dns::Record>)> {
        let zones = addressed.records.iter().flat_map(|(provider, zones)| {
            (zones.iter()).map(move |(zone, records)| (self.asked(provider, zone), records.clone()))
        });
        zones.collect()
    }

    /// Returns the addresses of each host whose machine the account of one of `asked` lists, and
    /// each account whose list failed, with why.
    pub(crate) async fn listed<'a>(
        &self,
        asked: impl Iterator<Item = &'a Asked>,
    ) -> (BTreeMap<Name, Vec<String>>, Vec<(Asked, schema::Error)>) {
        let mut addresses = BTreeMap::new();
        let mut unlisted = Vec::new();
        for asked in asked {
            let request = machine::Machines {
                account: asked.account.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(machines) => {
                    let held = machines.into_iter().filter_map(|machine| {
                        Some((machine.host.parse().ok()?, machine.addresses))
                    });
                    addresses.extend(held);
                }
                Err(error) => unlisted.push((asked.clone(), error)),
            }
        }
        (addresses, unlisted)
    }

    /// Has the provider of `planned`'s account plan it again and make `change`, sending the
    /// streams `streams` makes with each attempt of the request, and writes the outcome to `out`;
    /// returns whether it was made.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    pub(crate) async fn apply<S: Stated>(
        &self,
        planned: &Planned<S>,
        change: &Change,
        streams: impl Fn() -> Vec<BoxStream<'static, schema::Result<Bytes>>>,
        out: &mut (dyn Write + Send),
    ) -> Result<bool> {
        let Planned { asked, stated, .. } = planned;
        let request = (stated.clone()).apply(asked.account.clone(), change.clone());
        let message = || Message {
            value: request.clone(),
            streams: streams(),
        };
        let host = self.host(asked);
        match send(self.kernel, host.as_ref(), &asked.provider, message, ASK).await {
            Ok(outcome) => {
                writeln!(out, "{}", self::outcome(asked, change, &outcome))?;
                Ok(matches!(outcome, Outcome::Made(_) | Outcome::Deleted))
            }
            Err(error) => {
                writeln!(out, "{}", unapplied(asked, change, &error))?;
                Ok(false)
            }
        }
    }
}

/// A machine provider's account whose host holds no declaration, so its provider cannot answer
/// until the host is handed one: the machines the declaration states of it, each of which the
/// person consents to make.
#[derive(Debug, Clone)]
pub(crate) struct Awaiting {
    /// The account.
    pub(crate) asked: Asked,
    /// The host its provider runs on.
    pub(crate) host: Name,
    /// The machines stated of it.
    pub(crate) stated: Vec<machine::Machine>,
}

/// Returns the plan of the account `asked` of `plans`.
///
/// # Panics
///
/// Panics where `plans` holds no plan of `asked`.
pub(crate) fn of<'p, S>(plans: &'p [Planned<S>], asked: &Asked) -> &'p Planned<S> {
    plans
        .iter()
        .find(|planned| planned.asked == *asked)
        .expect("a step's account is one of the plan's")
}

/// Returns each host's addresses observed: as its kernel's status holds them in `held`, over that
/// as its kernel answered the declaration handed to it in `answered`, and over that as its
/// machine's provider lists them in `listed`.
pub(crate) fn addresses(
    held: &BTreeMap<Name, Vec<String>>,
    answered: &BTreeMap<Name, Vec<String>>,
    listed: &BTreeMap<Name, Vec<String>>,
) -> BTreeMap<Name, Vec<String>> {
    let layers = [held, answered, listed].into_iter().flatten();
    let layers = layers.map(|(host, addresses)| (host.clone(), addresses.clone()));
    layers.collect()
}

/// The inputs of a plan beside its providers: the declaration, what the deploy read of the
/// files, and what it observed of the hosts.
pub(crate) struct Stating<'a> {
    /// The declaration the hosts run; `None` before the locket's first deploy.
    pub(crate) running: Option<&'a Declaration>,
    /// What the files state.
    pub(crate) declared: &'a manifest::Declared,
    /// What the key derives for the declaration.
    pub(crate) keys: &'a manifest::Keys,
    /// The files, which state the records of the hostnames from the hosts' addresses.
    pub(crate) manifest: &'a Manifest<'a>,
    /// Each host's addresses, as its kernel's status holds them.
    pub(crate) held: BTreeMap<Name, Vec<String>>,
    /// The Mac this deploy brings in.
    pub(crate) bring_in: Option<Name>,
    /// The hosts that hold a declaration, as each answered.
    pub(crate) holding: BTreeSet<Name>,
}

/// What a deploy changes, as a person reads it before consent.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    /// What a person reads of the files.
    pub(crate) notes: Vec<Note>,
    /// The declaration the hosts run; `None` before the locket's first deploy.
    pub(crate) running: Option<Declaration>,
    /// The declaration.
    pub(crate) declaration: Declaration,
    /// Each machine provider's plan.
    pub(crate) machines: Vec<Planned<Vec<machine::Machine>>>,
    /// Each machine provider's account whose host holds no declaration, asked its plan once the
    /// host is handed one.
    pub(crate) awaiting: Vec<Awaiting>,
    /// Each bucket provider's plan.
    pub(crate) buckets: Vec<Planned<Vec<bucket::Bucket>>>,
    /// Each account whose buckets' access its provider did not answer, with why.
    pub(crate) unaccessed: Vec<(Asked, schema::Error)>,
    /// Each DNS provider's plan, of each zone.
    pub(crate) records: Vec<Planned<Vec<dns::Record>>>,
    /// Each account's plan.
    pub(crate) accounts: Vec<Planned<()>>,
    /// Each account whose machines did not list, with why.
    pub(crate) unlisted: Vec<(Asked, schema::Error)>,
    /// The hostnames whose records wait for their edge: for its machine to be made, or for it to
    /// be handed the declaration.
    pub(crate) pending: Vec<Pending>,
    /// The Mac this deploy brings in.
    pub(crate) bring_in: Option<Name>,
}

impl Plan {
    /// Returns the plan of `stating`, each provider asked through `providers`, but a machine
    /// provider whose host holds no declaration, which is [`Awaiting`]. The hostnames of an edge
    /// whose machine a plan makes, or of which no address is observed, are pending.
    ///
    /// # Errors
    ///
    /// Returns [`manifest::Error`] where the records of the hostnames are refused, or the
    /// buckets' access does not fill the declaration.
    pub(crate) async fn ask(
        providers: Providers<'_>,
        stating: &Stating<'_>,
    ) -> Result<Plan, manifest::Error> {
        let declared = stating.declared;
        let (asked, awaiting): (Vec<_>, Vec<_>) = (providers.machines(&declared.machines))
            .into_iter()
            .map(|(asked, stated)| match providers.host(&asked) {
                Some(host) if !stating.holding.contains(&host) => Err(Awaiting {
                    asked,
                    host,
                    stated,
                }),
                _ => Ok((asked, stated)),
            })
            .partition(Result::is_ok);
        let asked = asked.into_iter().filter_map(Result::ok).collect();
        let awaiting = awaiting.into_iter().filter_map(Result::err).collect();
        let machines = providers.plan(asked).await;
        let (listed, unlisted) = providers
            .listed(machines.iter().map(|planned| &planned.asked))
            .await;
        let addresses = addresses(&stating.held, &BTreeMap::new(), &listed);
        let unaddressed = (declared.declaration.hosts.keys())
            .filter(|host| addresses.get(*host).is_none_or(Vec::is_empty))
            .cloned();
        let awaited: BTreeSet<Name> = makes(&machines).into_keys().chain(unaddressed).collect();
        let addressed = stating.manifest.records(&addresses, &awaited)?;
        let records = providers.plan(providers.zones(&addressed)).await;
        let stated = providers.buckets(&declared.buckets);
        let (accessed, unaccessed) = providers.access(&stated).await;
        let buckets = providers.plan(stated).await;
        let declaration = manifest::accessed(declared, stating.keys, &accessed)?;
        let accounted = accounts(providers.command, providers.accounts, ACCOUNT);
        let accounts = providers
            .plan(accounted.into_iter().map(|asked| (asked, ())).collect())
            .await;
        Ok(Plan {
            notes: declared.notes.clone(),
            running: stating.running.cloned(),
            declaration,
            machines,
            awaiting,
            buckets,
            unaccessed,
            records,
            accounts,
            unlisted,
            pending: addressed.pending,
            bring_in: stating.bring_in.clone(),
        })
    }

    /// Returns each host whose machine a plan creates or replaces, with its account and the
    /// change that makes it.
    #[must_use]
    pub(crate) fn makes(&self) -> BTreeMap<Name, (&Asked, &Change)> {
        makes(&self.machines)
    }

    /// Returns the platform of the NixOS host whose machine `change` makes: the platform whose
    /// image the change is sent with. `None` for a change that makes no machine of a NixOS host.
    #[must_use]
    pub(crate) fn image(&self, change: &Change) -> Option<Platform> {
        let platform = self.declaration.hosts.get(&made(change)?)?.platform;
        (Class::from(platform) == Class::Nixos).then_some(platform)
    }

    /// Returns whether the declaration states anything but its serial differently from the one
    /// the hosts run.
    #[must_use]
    pub(crate) fn declares(&self) -> bool {
        !self
            .running
            .as_ref()
            .is_some_and(|running| same(running, &self.declaration))
    }

    /// Returns the account awaiting its host that states the machine of `host`.
    #[must_use]
    pub(crate) fn awaits(&self, host: &Name) -> Option<&Awaiting> {
        let states = |awaiting: &&Awaiting| {
            (awaiting.stated.iter()).any(|machine| machine.host == host.as_str())
        };
        self.awaiting.iter().find(states)
    }

    /// Returns whether the plan changes something: the declaration, a provider's account, a
    /// machine awaiting its provider's host, a record that waits for a machine, or the Mac brought
    /// in.
    #[must_use]
    pub(crate) fn changes(&self) -> bool {
        let planned =
            |plan: &schema::Result<Vec<Change>>| plan.as_ref().is_ok_and(|c| !c.is_empty());
        self.declares()
            || self.machines.iter().any(|planned_| planned(&planned_.plan))
            || self
                .awaiting
                .iter()
                .any(|awaiting| !awaiting.stated.is_empty())
            || self.buckets.iter().any(|planned_| planned(&planned_.plan))
            || self.records.iter().any(|planned_| planned(&planned_.plan))
            || self.accounts.iter().any(|planned_| planned(&planned_.plan))
            || !self.pending.is_empty()
            || self.bring_in.is_some()
    }

    /// Returns whether a provider answered no plan, or no list of its machines.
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

    /// Returns the question a person consents to the plan by, naming each machine it deletes or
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
    /// Writes the plan, a line each: the notes of the files; the declaration's changes and every
    /// grant; each provider's changes, or why it answered none; each machine awaiting its
    /// provider's host; each record that waits for its
    /// edge; each store path a builder makes; and the Mac brought in.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut lines: Vec<Line> = self
            .notes
            .iter()
            .map(|note| Line::warning(note.to_string()))
            .collect();
        lines.extend(changes(self.running.as_ref(), &self.declaration));
        lines.extend(grants(self.running.as_ref(), &self.declaration));
        lines.extend(self.unlisted.iter().map(|(asked, error)| {
            Line::error(format!("failed to list machines in {asked}: {error}"))
        }));
        lines.extend(self.unaccessed.iter().map(|(asked, error)| {
            Line::error(format!("failed to get bucket access in {asked}: {error}"))
        }));
        lines.extend(self.machines.iter().flat_map(planned));
        lines.extend(self.awaiting.iter().flat_map(|awaiting| {
            awaiting.stated.iter().map(|machine| {
                let text = format!(
                    "{}: machine {} (planned after {} receives the declaration)",
                    awaiting.asked, machine.host, awaiting.host
                );
                Line::change(Mark::New, text)
            })
        }));
        lines.extend(self.buckets.iter().flat_map(planned));
        lines.extend(self.records.iter().flat_map(planned));
        lines.extend(self.accounts.iter().flat_map(planned));
        let makes = self.makes();
        lines.extend(self.pending.iter().map(|pending| {
            let after = if makes.contains_key(&pending.host) {
                "after its machine is created".to_owned()
            } else {
                format!("after {} receives the declaration", pending.host)
            };
            Line::change(
                Mark::New,
                format!(
                    "{} {}: {} -> {} ({after})",
                    pending.vendor, pending.account, pending.name, pending.host
                ),
            )
        }));
        lines.extend(builds(self.running.as_ref(), &self.declaration));
        lines.extend(self.bring_in.iter().map(|host| {
            Line::change(
                Mark::New,
                format!(
                    "install {host} on this Mac: build its system here and activate it with sudo"
                ),
            )
        }));
        for line in lines {
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

/// Returns a line for each change of `planned`, or one of why its provider answered none.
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

/// Returns the line printed after `change` is applied in the account `asked`: a status line
/// where it was made, a note where the provider left it, an error where it failed.
fn outcome(asked: &Asked, change: &Change, outcome: &Outcome) -> Line {
    let resource = change.resource();
    let subject = format!("{} {} in {asked}", resource.kind, resource.name);
    match outcome {
        Outcome::Made(_) | Outcome::Deleted => {
            let verb = match change {
                Change::Create(_) => "Created",
                Change::Update(_) => "Updated",
                Change::Replace(_) => "Replaced",
                Change::Delete(_) => "Deleted",
            };
            Line::status(verb, subject)
        }
        Outcome::Left(reason) => Line::note(format!("left {subject} unchanged: {reason}")),
        Outcome::Failed(reason) => unapplied(asked, change, reason),
    }
}

/// Returns the error line of `change` in the account `asked`, which failed with `error`.
fn unapplied(asked: &Asked, change: &Change, error: &dyn fmt::Display) -> Line {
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

/// Returns each host whose machine one of `machines` creates or replaces, with its account and
/// the change that makes it.
fn makes(machines: &[Planned<Vec<machine::Machine>>]) -> BTreeMap<Name, (&Asked, &Change)> {
    let planned =
        (machines.iter()).filter_map(|planned| Some((&planned.asked, planned.plan.as_ref().ok()?)));
    let made = planned.flat_map(|(asked, changes)| {
        (changes.iter()).filter_map(move |change| Some((made(change)?, (asked, change))))
    });
    made.collect()
}

/// Returns the host whose machine `change` creates or replaces.
fn made(change: &Change) -> Option<Name> {
    match change {
        Change::Create(made) | Change::Replace(Update { to: made, .. }) => made.name.parse().ok(),
        Change::Update(_) | Change::Delete(_) => None,
    }
}

/// Returns whether `a` and `b` state the same, whatever their serials.
fn same(a: &Declaration, b: &Declaration) -> bool {
    Declaration {
        serial: b.serial,
        ..a.clone()
    } == *b
}

/// Returns a line for each store path of `declaration` a builder makes, that `running` does not
/// state: each host's system and each app's output, with the derivation and its platform.
fn builds(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let stated = |declaration: &Declaration| -> BTreeMap<String, Built> {
        let systems = (declaration.hosts.iter()).filter_map(|(host, stated)| {
            Some((format!("system for {host}"), stated.system.clone()?))
        });
        let apps = (declaration.components.iter()).filter_map(|(name, component)| match &component
            .source
        {
            Source::Store(built) => Some((format!("app {name}"), built.clone())),
            Source::Native | Source::Release => None,
        });
        systems.chain(apps).collect()
    };
    let held: BTreeSet<Built> = running
        .map(stated)
        .unwrap_or_default()
        .into_values()
        .collect();
    stated(declaration)
        .into_iter()
        .filter(|(_, built)| !held.contains(built))
        .map(|(of, built)| {
            let derivation = &built.derivation;
            Line::change(
                Mark::New,
                format!("build {of}: {} on {}", derivation.path, derivation.platform),
            )
        })
        .collect()
}

/// Returns the changes from `running`, the declaration the hosts run, if any, to `declaration`:
/// each host, component and topic new, removed or changed, by name, the hosts of each role where
/// they change, and how many are unchanged. Serials are not compared.
fn changes(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let none = empty(declaration);
    let running = running.unwrap_or(&none);
    let mut lines = Vec::new();
    let hosts = compare(
        "host",
        &running.hosts,
        &declaration.hosts,
        host_changes,
        host_summary,
        &mut lines,
    );
    let components = compare(
        "component",
        &running.components,
        &declaration.components,
        component_changes,
        placement,
        &mut lines,
    );
    let topics = compare(
        "topic",
        &running.topics,
        &declaration.topics,
        |_, _| vec!["retention"],
        retention,
        &mut lines,
    );
    let roles = [
        ("logs", &running.logs, &declaration.logs),
        ("objects", &running.objects, &declaration.objects),
        ("builders", &running.builders, &declaration.builders),
        ("edges", &running.edges, &declaration.edges),
    ];
    for (role, held, stated) in roles {
        if held != stated {
            lines.push(Line::change(
                Mark::Change,
                format!("{role}: {}", stated.join(", ")),
            ));
        }
    }
    lines.extend(hostnames(running, declaration));
    for (count, noun) in [
        (hosts, "host"),
        (components, "component"),
        (topics, "topic"),
    ] {
        if count > 0 {
            lines.push(Line::change(
                Mark::Same,
                format!("{} unchanged", counted(count, noun)),
            ));
        }
    }
    lines
}

/// Returns a line for each hostname a host serves that is new, changed or removed from `running`
/// to `declaration`: the hostname, its host, and each public port to the port of the host it
/// reaches, `hostname mail.example.org on exeter: 25 → 10025, 443 → 10443`.
fn hostnames(running: &Declaration, declaration: &Declaration) -> Vec<Line> {
    let served = |held: &Declaration| -> BTreeMap<(Hostname, Name), BTreeMap<u16, u16>> {
        held.hosts
            .iter()
            .flat_map(|(host, stated)| {
                (stated.hostnames.iter())
                    .map(|(name, ports)| ((name.clone(), host.clone()), ports.clone()))
            })
            .collect()
    };
    let (old, new) = (served(running), served(declaration));
    let line = |mark: Mark, (name, host): &(Hostname, Name), ports: &BTreeMap<u16, u16>| {
        let ports: Vec<String> = ports
            .iter()
            .map(|(port, to)| format!("{port} → {to}"))
            .collect();
        Line::change(
            mark,
            format!("hostname {name} on {host}: {}", ports.join(", ")),
        )
    };
    let keys: BTreeSet<&(Hostname, Name)> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    for key in keys {
        match (old.get(key), new.get(key)) {
            (None, Some(ports)) => lines.push(line(Mark::New, key, ports)),
            (Some(ports), None) => lines.push(line(Mark::Remove, key, ports)),
            (Some(held), Some(ports)) if held != ports => {
                lines.push(line(Mark::Change, key, ports));
            }
            _ => {}
        }
    }
    lines
}

/// Returns a declaration of the locket of `like` that states nothing.
fn empty(like: &Declaration) -> Declaration {
    Declaration {
        locket: like.locket.clone(),
        serial: 0,
        hosts: BTreeMap::new(),
        logs: like.logs.clone(),
        objects: like.objects.clone(),
        builders: like.builders.clone(),
        edges: like.edges.clone(),
        components: BTreeMap::new(),
        topics: BTreeMap::new(),
    }
}

/// Pushes to `lines` a line for each of `new` the `old` lacks, each of `old` the `new` lacks,
/// and each that differs, by name; returns how many are equal.
fn compare<K: Ord + fmt::Display, T: PartialEq>(
    kind: &str,
    old: &BTreeMap<K, T>,
    new: &BTreeMap<K, T>,
    changed: fn(&T, &T) -> Vec<&'static str>,
    summary: fn(&T) -> String,
    lines: &mut Vec<Line>,
) -> usize {
    let names: BTreeSet<&K> = old.keys().chain(new.keys()).collect();
    let mut unchanged = 0;
    for name in names {
        match (old.get(name), new.get(name)) {
            (None, Some(new)) => {
                lines.push(Line::change(
                    Mark::New,
                    format!("{kind} {name}: {}", summary(new)),
                ));
            }
            (Some(_), None) => lines.push(Line::change(Mark::Remove, format!("{kind} {name}"))),
            (Some(old), Some(new)) if old != new => {
                let fields = changed(old, new).join(", ");
                lines.push(Line::change(
                    Mark::Change,
                    format!("{kind} {name}: {fields}"),
                ));
            }
            _ => unchanged += 1,
        }
    }
    unchanged
}

/// Returns the names of the fields that differ.
fn differing<const N: usize>(fields: [(&'static str, bool); N]) -> Vec<&'static str> {
    fields
        .into_iter()
        .filter(|(_, differs)| *differs)
        .map(|(name, _)| name)
        .collect()
}

/// Returns the fields of a host that differ.
fn host_changes(old: &Host, new: &Host) -> Vec<&'static str> {
    differing([
        ("id", old.id != new.id),
        ("platform", old.platform != new.platform),
        ("system", old.system != new.system),
        ("machine", old.machine != new.machine),
        ("hostnames", old.hostnames != new.hostnames),
    ])
}

/// Returns the fields of a component that differ.
fn component_changes(old: &Component, new: &Component) -> Vec<&'static str> {
    differing([
        ("source", old.source != new.source),
        ("world", old.world != new.world),
        ("hosts", old.hosts != new.hosts),
        ("hostnames", old.hostnames != new.hostnames),
        ("settings", old.settings != new.settings),
        ("grants", old.grants != new.grants),
        ("memory", old.memory != new.memory),
    ])
}

/// Returns a new host's platform, and the provider, account and settings of its machine. A
/// guest shows the host it runs on, its memory and its disk.
fn host_summary(host: &Host) -> String {
    let platform = host.platform.as_str();
    let Some(machine) = &host.machine else {
        return platform.to_owned();
    };
    let (provider, account) = (&machine.provider, &machine.account);
    let guest = toml::de::ValueDeserializer::parse(&machine.settings)
        .ok()
        .and_then(|settings| machine::Guest::deserialize(settings).ok());
    match guest {
        Some(guest) => format!("{platform} on {provider} {account}, {guest}"),
        None => format!("{platform} on {provider} {account} {}", machine.settings),
    }
}

/// Returns where a new component runs.
fn placement(component: &Component) -> String {
    match component.hosts.as_slice() {
        [] => "on no host".to_owned(),
        hosts => format!("on {}", hosts.join(", ")),
    }
}

/// Returns a topic's retention as a person reads it.
fn retention(retention: &Retention) -> String {
    match retention {
        Retention::Forever => "kept forever".to_owned(),
        Retention::Compact => "compacted to the newest event per key".to_owned(),
        Retention::Period(seconds) => format!("kept {} days", seconds / (24 * 60 * 60)),
    }
}

/// Returns a line for each WebAssembly component of `declaration` and what its imports reach:
/// new where `running` lacks it, changed where its grants differ.
fn grants(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let webassembly = declaration
        .components
        .iter()
        .filter(|(_, component)| component.source != Source::Native);
    webassembly
        .map(|(name, component)| {
            let held = running.and_then(|running| running.components.get(name));
            let mark = match held {
                None => Mark::New,
                Some(held) if held.grants != component.grants => Mark::Change,
                Some(_) => Mark::Same,
            };
            Line::change(
                mark,
                format!("grants {name}: {}", reached(&component.grants)),
            )
        })
        .collect()
}

/// Returns `grants` as a list of each kind and what it grants, or `none`.
fn reached(grants: &Grants) -> String {
    let mode = |mode: &Mode| match mode {
        Mode::Read => "read",
        Mode::Write => "write",
    };
    let listed = |items: Vec<String>| items.join(", ");
    let mut parts = Vec::new();
    if !grants.filesystem.is_empty() {
        let paths = grants
            .filesystem
            .iter()
            .map(|(path, how)| format!("{path} {}", mode(how)));
        parts.push(format!("filesystem {}", listed(paths.collect())));
    }
    if grants.state {
        parts.push("state".to_owned());
    }
    if !grants.sockets.listen.is_empty() {
        let ports = grants.sockets.listen.iter().map(u16::to_string);
        parts.push(format!("listen {}", listed(ports.collect())));
    }
    if !grants.sockets.loopback.is_empty() {
        let ports = grants.sockets.loopback.iter().map(u16::to_string);
        parts.push(format!("loopback {}", listed(ports.collect())));
    }
    if !grants.sockets.connect.is_empty() {
        parts.push(format!("connect {}", grants.sockets.connect.join(", ")));
    }
    if !grants.http.is_empty() {
        let authorities = grants.http.iter().map(ToString::to_string);
        parts.push(format!("http {}", listed(authorities.collect())));
    }
    if !grants.proc.is_empty() {
        parts.push(format!("proc {}", grants.proc.join(", ")));
    }
    if !grants.keys.is_empty() {
        parts.push(format!("keys {}", grants.keys.join(", ")));
    }
    if !grants.topics.is_empty() {
        let topics = grants
            .topics
            .iter()
            .map(|(topic, how)| format!("{topic} {}", mode(how)));
        parts.push(format!("topics {}", listed(topics.collect())));
    }
    if !grants.containers.is_empty() {
        let containers = grants
            .containers
            .iter()
            .map(|(name, how)| format!("{name} {}", mode(how)));
        parts.push(format!("containers {}", listed(containers.collect())));
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join("; ")
    }
}
