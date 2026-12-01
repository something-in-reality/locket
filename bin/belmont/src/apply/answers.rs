//! [`Answers`]: the question the machines' [`Plan`] asks, asked once, and the answer, which owns
//! the plan it answers. [`Plan::ask`] is the one constructor, so a plan is published only once it
//! has been asked.

use anstream::println;
use anyhow::Result;
use identity::Name;

use super::{Plan, line};
use crate::terminal::{self, Answer};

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

    /// Returns the question the plan asks of this Mac, as `apply` asks it.
    pub(super) fn question(&self) -> Option<String> {
        let (nodename, host) = self.confirms()?;
        Some(format!(
            "take this Mac, {nodename}, for host {host}, with its system, secrets and guests"
        ))
    }

    /// Asks the plan's question at the terminal, when it has one, and returns the answered plan.
    /// A question declined or without a terminal to answer it leaves the machines as they are:
    /// the Mac's line says so, and the result is `None`.
    ///
    /// # Errors
    ///
    /// The terminal failing to read.
    pub(super) fn ask(self) -> Result<Option<Answers>> {
        let Some(question) = self.question() else {
            return Ok(Some(Answers { plan: self }));
        };
        let why = match terminal::ask(&question)? {
            Answer::Yes => return Ok(Some(Answers { plan: self })),
            Answer::No => "declined",
            Answer::Unasked => "no terminal to answer",
        };
        if let Some((_, host)) = self.confirms() {
            let detail = format!("{why}: {question}");
            println!("{}", line(&self.columns(), host, "left", detail));
        }
        Ok(None)
    }
}

impl Answers {
    /// Returns the plan answered.
    pub(super) fn into_plan(self) -> Plan {
        self.plan
    }
}
