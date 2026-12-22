//! `locket diff`: runs a deploy of the files in the simulation, from what was last observed of the
//! locket, and prints what it does ([`diff()`]).
//!
//! Observing reads what a deploy reads before it asks for consent, and changes nothing: the
//! running declaration, the hosts' statuses, switches and certificates, and what each provider reads
//! of its accounts to plan. The [`Observation`] is kept in the locket's state on this machine, from
//! which `--offline` runs again.
//!
//! The plan that a person consents to is still the one [`deploy`](crate::deploy) asks the providers
//! for, because a provider applies only the exact changes that it plans again from the vendor's
//! answers. The run's plan comes from the same providers and the same answers, so a difference
//! between the two is a mistake of a stand-in, which is shown as a warning.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use http::Uri;
use schema::Name;
use schema::nix::StorePath;
use tokio::time::Instant;

use crate::deploy::{Observed, Prepared, shown};
use crate::expect::{Expectations, changes};
use crate::line::{Line, elapsed};
use crate::observation::{Observation, derivations};
use crate::operator::{Address, Operator, Within};
use crate::plan::{Plan, Providers};
use crate::run::{Change, Ran, plain};
use crate::{Exit, Machine, key};

/// How `diff` observes the locket, and what is expected of the change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Options {
    /// The file of [`Expectations`], relative to the working directory.
    pub(crate) expect: Option<PathBuf>,
    /// Whether to run from what the last `diff` observed, and contact nothing.
    pub(crate) offline: bool,
}

/// Runs a deploy of the locket `locket` from the files `within` finds in the simulation, and writes
/// to `out` what it does. Returns [`Exit::Failed`] if the deploy fails in the simulation, or an
/// expectation of `options` is not met.
///
/// # Errors
///
/// Returns the errors of the expectations, the key, the files, the kernel and the database, a
/// [`Refusal`](crate::Refusal) that a deploy returns before it asks for consent, and an error if the
/// simulation cannot run.
pub(crate) async fn diff(
    machine: &Machine,
    within: &Within,
    locket: Option<&Name>,
    options: &Options,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let started = Instant::now();
    let expected = match &options.expect {
        Some(file) => {
            let text = std::fs::read_to_string(machine.working.join(file));
            let text = text.with_context(|| format!("failed to read `{}`", file.display()))?;
            text.parse()?
        }
        None => Expectations::default(),
    };
    let root = key::read(machine)?;
    let prepared = Prepared::read(&root, within, locket, machine).await?;
    let operator = Operator::new(&root, Address::from(&prepared.directory.locket), machine);
    let kept = operator.observed()?;
    let evaluated = prepared.printed.hosts.get(&prepared.directory.locket.name);
    let evaluated = evaluated.into_iter().flat_map(BTreeMap::values);
    let mut systems: BTreeSet<StorePath> =
        (evaluated.map(|host| host.system.derivation.clone())).collect();
    // What a system boots only adds restarts to the diff, which says where it is not known.
    let boots = async |systems: BTreeSet<StorePath>| {
        machine.nix().boots(&systems).await.unwrap_or_default()
    };
    let (observation, planned, boots) = if options.offline {
        (Observation::read(&kept)?, None, boots(systems).await)
    } else {
        let local = operator.kernel(prepared.command.clone()).await?;
        let observed = Observed::read(&operator, &local).await?;
        let accounts = manifest::accounts(&prepared.directory.locket);
        let providers = Providers {
            kernel: &local.kernel,
            command: &prepared.command,
            accounts: &accounts,
        };
        let plan = Plan::ask(providers, &root, &observed, &prepared).await?;
        if plan.failed() {
            write!(out, "{plan}")?;
            return Ok(Exit::Failed);
        }
        systems.extend(observed.declaration().into_iter().flat_map(derivations));
        let boots = boots(systems).await;
        let observation = Observation::of(&observed, &local, &boots).await?;
        observation.write(&kept)?;
        (observation, Some(shown(&plan, &observed)), boots)
    };
    let change = Change {
        directory: prepared.directory,
        printed: prepared.printed,
        key: machine.key.clone()?,
        root: machine.root.clone(),
        release: machine.release.clone()?.components,
        observation,
        boots,
        asked: expected.asked().cloned().collect(),
    };
    let ran = change.run().await?;
    let exit = show(&ran, planned.as_deref(), &expected, out)?;
    if exit == Exit::Converged {
        let took = format!("diff in {}", elapsed(started.elapsed()));
        writeln!(out, "{}", Line::status("Finished", took))?;
    }
    Ok(exit)
}

/// Writes to `out` what `ran` did: its plan, with a warning for each line in which it differs from
/// `planned`, the plan from the vendors themselves; what the hosts did; what the run assumed; and an
/// error for each of `expected` that it does not meet. Returns how the diff ends.
///
/// # Errors
///
/// Returns the error of `out`.
fn show(
    ran: &Ran,
    planned: Option<&str>,
    expected: &Expectations,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let mut shown = ran.planned.clone();
    shown.extend(ran.did.iter().map(ToString::to_string));
    let mut lines = shown.clone();
    if let Some(planned) = planned {
        lines.extend(differ(planned, &ran.planned).iter().map(Line::to_string));
    }
    lines.extend(ran.assumed.iter().map(ToString::to_string));
    let shown: Vec<String> = shown.iter().map(|line| plain(line)).collect();
    let answered = |url: &Uri| ran.answers.get(&url.to_string()).copied();
    let unmet = expected.unmet(&shown, answered);
    let unmet: Vec<Line> = (unmet.iter())
        .map(|unmet| Line::error(format!("expected `{unmet}`")))
        .collect();
    lines.extend(unmet.iter().map(Line::to_string));
    for line in lines {
        writeln!(out, "{line}")?;
    }
    let failed = match ran.exit {
        Exit::Converged if unmet.is_empty() => return Ok(Exit::Converged),
        Exit::Converged => "the change is not as expected",
        _ => "the deploy fails in the simulation",
    };
    writeln!(out, "{}", Line::error(failed))?;
    Ok(Exit::Failed)
}

/// Returns a warning for each change that one of two plans has and the other does not: `live`, from
/// the vendors' own answers, and `simulated`, by line.
fn differ(live: &str, simulated: &[String]) -> Vec<Line> {
    fn counted(lines: impl Iterator<Item = String>) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for line in lines.filter(|line| changes(line)) {
            *counts.entry(line).or_default() += 1;
        }
        counts
    }
    let live = counted(live.lines().map(plain));
    let simulated = counted(simulated.iter().map(|line| plain(line)));
    let every: BTreeSet<&String> = live.keys().chain(simulated.keys()).collect();
    let differ = every.into_iter().filter_map(|line| {
        let count = |plan: &BTreeMap<String, usize>| plan.get(line).copied().unwrap_or_default();
        match count(&live).cmp(&count(&simulated)) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(format!(
                "a deploy also plans `{line}`, which the simulation does not"
            )),
            std::cmp::Ordering::Less => Some(format!(
                "a deploy does not plan `{line}`, which the simulation does"
            )),
        }
    });
    differ.map(Line::warning).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{differ, show};
    use crate::Exit;
    use crate::expect::Expectations;
    use crate::line::{Line, Mark};
    use crate::run::{Ran, plain};

    /// Returns a run that plans one record and ends with `exit`.
    fn ran(exit: Exit) -> Ran {
        Ran {
            planned: vec!["+ cloudflare example.org: www".to_owned()],
            did: vec![Line::change(Mark::Change, "cloud restarts")],
            assumed: vec![Line::note("assumed")],
            answers: BTreeMap::new(),
            exit,
        }
    }

    /// Returns how the diff of a run that ends with `exit` ends, with the text it shows, given
    /// the text `expected` of the file of expectations.
    fn shown(exit: Exit, expected: &str) -> (Exit, String) {
        let expected: Expectations = expected.parse().expect("the expectations parse");
        let mut out = Vec::new();
        let exit = show(&ran(exit), None, &expected, &mut out).expect("it is written");
        (exit, plain(&String::from_utf8_lossy(&out)))
    }

    #[test]
    fn a_diff_fails_where_an_expectation_is_unmet_and_names_it() {
        let (exit, text) = shown(Exit::Converged, "www\nnever restarts\n");
        assert_eq!(exit, Exit::Failed);
        let expected = "+ cloudflare example.org: www\n~ cloud restarts\nnote: assumed\n\
            error: expected `never restarts`\nerror: the change is not as expected\n";
        assert_eq!(text, expected);
        assert_eq!(shown(Exit::Converged, "www\n").0, Exit::Converged);
    }

    #[test]
    fn a_diff_fails_where_the_deploy_fails_in_the_simulation() {
        for exit in [Exit::Failed, Exit::Unfinished] {
            assert_eq!(shown(exit, "www\n").0, Exit::Failed);
        }
    }

    #[test]
    fn a_change_that_only_one_of_the_two_plans_has_is_a_warning() {
        let live = "+ a\n- b\n= 2 topics unchanged\n";
        let simulated = ["+ a", "+ c"].map(str::to_owned);
        let differ: Vec<String> = (differ(live, &simulated).iter())
            .map(|line| plain(&line.to_string()))
            .collect();
        let expected = [
            "warning: a deploy does not plan `+ c`, which the simulation does",
            "warning: a deploy also plans `- b`, which the simulation does not",
        ];
        assert_eq!(differ, expected);
    }
}
