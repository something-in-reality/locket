//! [`Answers`]: the questions a [`Plan`] asks, each asked once, and the answers, which own the
//! plan they answer. [`Plan::ask`] is the one constructor, so a plan is published only once it
//! has been asked.

use std::collections::BTreeSet;
use std::io::{self, IsTerminal as _};

use anyhow::{Result, bail};
use identity::Name;
use provision::{Question, Settle};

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
    /// declared host, is the one darwin host declared; then each [`Question`] of the provider
    /// plan that `delete` does not answer. A declined question ends the run.
    ///
    /// # Errors
    ///
    /// A question declined, or asked without a terminal to ask at, and `delete` naming a
    /// resource the plan neither removes nor replaces.
    pub(super) fn ask(self, delete: &BTreeSet<String>) -> Result<Answers> {
        if let Some((nodename, host)) = self.confirms() {
            confirm(nodename, host)?;
        }
        let questions: Vec<Question<'_>> = self.resources.questions().collect();
        if let Some(unknown) = delete.iter().find(|named| {
            !questions
                .iter()
                .filter_map(Question::resource)
                .any(|resource| resource.to_string() == **named)
        }) {
            bail!(
                "--delete names `{unknown}`, which the plan neither removes nor replaces; nothing \
                 was appended"
            );
        }
        let mut answered = provision::Answers::default();
        for question in questions {
            answer(question, delete, &mut answered)?;
        }
        Ok(Answers {
            plan: self,
            answered,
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

/// Answers `question` into `answered`: a resource `delete` names is agreed to, and any other
/// question is asked at a terminal. A removal may instead be orphaned; any other answer ends the
/// run with nothing appended.
fn answer(
    question: Question<'_>,
    delete: &BTreeSet<String>,
    answered: &mut provision::Answers,
) -> Result<()> {
    if let Some(resource) = question.resource()
        && delete.contains(&resource.to_string())
    {
        answered.agreed.insert(resource.clone());
        return Ok(());
    }
    if !terminal() {
        match question {
            Question::Adopt(count) => bail!(
                "the plan adopts {count} resources the providers hold without the cluster's id \
                 and standard input is no terminal; nothing was appended; run `belmont apply` at \
                 a terminal to adopt them"
            ),
            Question::Remove(entry) | Question::Replace(entry) => bail!(
                "the plan would {question} and standard input is no terminal; nothing was \
                 appended; pass --delete '{}' to agree",
                entry.resource
            ),
            Question::Settle(_) => bail!(
                "{question} and standard input is no terminal; nothing was appended; run \
                 `belmont apply` at a terminal to settle them"
            ),
        }
    }
    let asked = match question {
        Question::Adopt(_) => format!("{question}? [y/N]"),
        Question::Remove(entry) => format!("{question} ({})? [y/o/N]", entry.detail()),
        Question::Replace(entry) => format!("{question} ({})? [y/N]", entry.detail()),
        Question::Settle(_) => {
            format!("{question}; [c]reate them again, [f]orget them, or [N]")
        }
    };
    match (question, ask(&asked)?) {
        (Question::Adopt(_), 'y') | (Question::Remove(_), 'o') => {}
        (Question::Remove(entry) | Question::Replace(entry), 'y') => {
            answered.agreed.insert(entry.resource.clone());
        }
        (Question::Settle(_), 'c') => answered.settle = Settle::Create,
        (Question::Settle(_), 'f') => answered.settle = Settle::Forget,
        _ => bail!("nothing was appended"),
    }
    Ok(())
}
