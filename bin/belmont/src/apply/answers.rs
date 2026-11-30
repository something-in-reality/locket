//! [`Answers`]: the questions a [`Plan`] asks, each asked once, and the answers, which own the
//! plan they answer. [`Plan::ask`] is the one constructor, so a plan is published only once it
//! has been asked.

use std::collections::BTreeSet;
use std::io::{self, IsTerminal as _};

use anyhow::{Result, bail};
use identity::Name;
use provision::{Entry, Resource, Settle};

use super::Plan;

/// A [`Plan`] with the answers to every question it asks: what the provider pass agrees to and
/// how it settles creates without an outcome.
pub(super) struct Answers {
    plan: Plan,
    answered: provision::Answers,
}

impl Plan {
    /// Returns what the plan asks of this Mac: its host name, which names no declared host, and
    /// the one darwin host declared, which the Mac is taken for once the answer is yes.
    pub(super) fn confirms(&self) -> Option<(&str, &Name)> {
        let nodename = self.unnamed.as_deref()?;
        let (host, ..) = self.mac.as_ref()?;
        Some((nodename, host))
    }

    /// Asks each question of the plan once, in order: whether this Mac, whose host name names no
    /// declared host, is the one darwin host declared; whether to adopt the resources held
    /// without the cluster's id; each removal and replacement `delete` does not agree to; and how
    /// to settle creates without an outcome. A declined question ends the run.
    ///
    /// # Errors
    ///
    /// A question declined, or asked without a terminal to ask at, and `delete` naming a
    /// resource the plan neither removes nor replaces.
    pub(super) fn ask(self, delete: &BTreeSet<String>) -> Result<Answers> {
        if let Some((nodename, host)) = self.confirms() {
            confirm(nodename, host)?;
        }
        adopt(&self.resources)?;
        let agreed = agreed(&self.resources, delete)?;
        let settle = settle(&self.resources)?;
        Ok(Answers {
            plan: self,
            answered: provision::Answers { agreed, settle },
        })
    }
}

impl Answers {
    /// Returns the plan and its answers.
    pub(super) fn into_parts(self) -> (Plan, provision::Answers) {
        (self.plan, self.answered)
    }
}

/// Returns whether `standard input` is a terminal to ask at.
fn terminal() -> bool {
    io::stdin().is_terminal()
}

/// Asks `question` on standard error and returns the answer's first character, lower case.
fn ask(question: &str) -> Result<char> {
    eprint!("{question} ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer
        .trim()
        .chars()
        .next()
        .unwrap_or('n')
        .to_ascii_lowercase())
}

/// Asks, at a terminal, whether this Mac, whose host name `nodename` names no declared host, is
/// `host`, the one darwin host declared, and returns when the answer is yes.
fn confirm(nodename: &str, host: &Name) -> Result<()> {
    if !terminal() {
        bail!(
            "this Mac's host name `{nodename}` names no declared host, and standard input is no \
             terminal to ask whether it is host `{host}`; nothing was changed; `belmont build \
             {host}` makes it that host"
        );
    }
    match ask(&format!(
        "this Mac's host name `{nodename}` names no declared host; is this Mac host `{host}`, \
         to take its system, secrets and guests? [y/N]"
    ))? {
        'y' => Ok(()),
        _ => bail!("nothing was changed"),
    }
}

/// Returns the resources of `plan` whose question, [`Entry::asks`], is agreed to: each that
/// `delete` names, and each other one asked per resource at a terminal. A removal may instead be
/// orphaned; any other answer appends nothing.
fn agreed(plan: &[Entry], delete: &BTreeSet<String>) -> Result<BTreeSet<Resource>> {
    let asked: Vec<(&Entry, &str, String)> = plan
        .iter()
        .filter_map(|entry| Some((entry, entry.asks()?, entry.resource.to_string())))
        .collect();
    if let Some(unknown) = delete
        .iter()
        .find(|named| !asked.iter().any(|(.., resource)| resource == *named))
    {
        bail!(
            "--delete names `{unknown}`, which the plan neither removes nor replaces; nothing was \
             appended"
        );
    }
    let mut agreed = BTreeSet::new();
    for (entry, verb, resource) in asked {
        if delete.contains(&resource) {
            agreed.insert(entry.resource.clone());
            continue;
        }
        if !terminal() {
            bail!(
                "the plan would {verb} {resource} and standard input is no terminal; nothing was \
                 appended; pass --delete '{resource}' to agree"
            );
        }
        let orphans = entry.is_removal();
        let choices = if orphans { "[y/o/N]" } else { "[y/N]" };
        match ask(&format!(
            "{verb} {resource} ({})? {choices}",
            entry.detail()
        ))? {
            'y' => {
                agreed.insert(entry.resource.clone());
            }
            'o' if orphans => {}
            _ => bail!("nothing was appended"),
        }
    }
    Ok(agreed)
}

/// Asks, at a terminal, whether to adopt each resource `plan` finds held without the cluster's
/// id, and returns when the answer is yes or the plan adopts nothing.
fn adopt(plan: &[Entry]) -> Result<()> {
    let count = plan.iter().filter(|entry| entry.is_adoption()).count();
    if count == 0 {
        return Ok(());
    }
    if !terminal() {
        bail!(
            "the plan adopts {count} resources the providers hold without the cluster's id and \
             standard input is no terminal; nothing was appended; run `belmont apply` at a \
             terminal to adopt them"
        );
    }
    match ask(&format!(
        "adopt {count} resources the providers hold without the cluster's id? [y/N]"
    ))? {
        'y' => Ok(()),
        _ => bail!("nothing was appended"),
    }
}

/// Returns the answer to the question of `plan`'s pending creates, asked at a terminal.
fn settle(plan: &[Entry]) -> Result<Settle> {
    let count = plan
        .iter()
        .filter(|entry| matches!(entry.change, provision::Change::Pending { .. }))
        .count();
    if count == 0 {
        return Ok(Settle::Create);
    }
    if !terminal() {
        bail!(
            "{count} creates have no outcome and standard input is no terminal; nothing was \
             appended; run `belmont apply` at a terminal to settle them"
        );
    }
    match ask(&format!(
        "{count} creates have no outcome; [c]reate them again, [f]orget them, or [N]"
    ))? {
        'c' => Ok(Settle::Create),
        'f' => Ok(Settle::Forget),
        _ => bail!("nothing was appended"),
    }
}
