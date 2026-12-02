//! [`Answers`]: the question the machines' [`Plan`] asks, asked once, and the answer, which owns
//! the plan it answers. [`Plan::ask`] is the one constructor, so a plan is published only once it
//! has been asked.

use anstream::println;
use anyhow::Result;
use identity::Name;

use super::Plan;
use crate::layout::{Detail, Layout, Line, Mark};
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
        Some((nodename, self.mac.as_ref()?))
    }

    /// Returns the question the plan asks of this Mac, as `apply` asks it.
    pub(super) fn question(&self) -> Option<String> {
        let (nodename, host) = self.confirms()?;
        Some(format!(
            "this Mac's host name is `{nodename}`; configure it as host `{host}`"
        ))
    }

    /// Asks the plan's question at the terminal, when it has one, and returns the answered plan;
    /// `yes` answers it without asking. A question declined or without a terminal to answer it leaves the machines as they are:
    /// the Mac's line, laid out for `layout`, says so, and the result is `None`.
    ///
    /// # Errors
    ///
    /// The terminal failing to read.
    pub(super) fn ask(self, layout: &Layout, yes: bool) -> Result<Option<Answers>> {
        let Some(question) = self.question() else {
            return Ok(Some(Answers { plan: self }));
        };
        let answer = terminal::ask(&question, yes)?;
        if answer == Answer::Yes {
            return Ok(Some(Answers { plan: self }));
        }
        if let Some((nodename, host)) = self.confirms() {
            let detail = match answer {
                Answer::Unasked => format!(
                    "host name `{nodename}` names no declared host; confirm at a terminal, or \
                     rename this Mac: sudo scutil --set LocalHostName {host}"
                ),
                _ => String::from("declined"),
            };
            let line = Line::new(Mark::Left, host.as_str().into()).with(Detail::Text(detail));
            println!("{}", self.section().table(layout).line(&line));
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
