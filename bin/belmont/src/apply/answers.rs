//! [`Answers`]: the question the machines' [`Plan`] asks, asked once, and the answer, which owns
//! the plan it answers. [`Plan::ask`] is the one constructor, so a plan is published only once it
//! has been asked. [`ask`] and [`terminal`] are how every section of `apply` asks.

use std::io::{self, IsTerminal as _};

use anyhow::{Result, bail};
use identity::Name;

use super::Plan;

/// A [`Plan`] whose question is answered.
pub(super) struct Answers {
    plan: Plan,
}

impl Plan {
    /// Returns what the plan asks of this Mac: its host name, which names no declared host, and
    /// the one darwin host declared, which the Mac is taken for once the answer is yes.
    pub(super) fn confirms(&self) -> Option<(&str, &Name)> {
        let nodename = self.unnamed.as_deref()?;
        let (host, ..) = self.mac.as_ref()?;
        Some((nodename, host))
    }

    /// Asks whether this Mac, whose host name names no declared host, is the one darwin host
    /// declared, when the plan takes it for that host.
    ///
    /// # Errors
    ///
    /// The question declined, or asked without a terminal to ask at.
    pub(super) fn ask(self) -> Result<Answers> {
        if let Some((nodename, host)) = self.confirms() {
            confirm(nodename, host)?;
        }
        Ok(Answers { plan: self })
    }
}

impl Answers {
    /// Returns the plan answered.
    pub(super) fn into_plan(self) -> Plan {
        self.plan
    }
}

/// Returns whether `standard input` is a terminal to ask at.
pub(super) fn terminal() -> bool {
    io::stdin().is_terminal()
}

/// Asks `question` on standard error and returns the answer's first character, lower case.
pub(super) fn ask(question: &str) -> Result<char> {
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
             terminal to ask whether it is host `{host}`; nothing was changed; run `belmont \
             apply` at a terminal to answer"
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
