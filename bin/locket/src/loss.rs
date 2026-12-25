//! What a deploy loses that cannot be made again, such as a machine's disk, or what is open on the
//! host that a person works on when it restarts. None of it is lost until a person names the resource:
//! at the prompt, or with `--losing`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::Result;
use schema::resource::Key;

use crate::line::Line;
use crate::story::{short, subject};
use crate::{Machine, Refusal};

/// A change that loses something.
#[derive(Debug)]
pub(crate) struct Loss {
    /// What shows the change.
    pub(crate) lines: Vec<Line>,
    pub(crate) what: String,
}

#[derive(Debug, Default)]
pub(crate) struct Losses {
    changes: BTreeMap<Key, Loss>,
    named: BTreeSet<Key>,
    /// The controllers that cannot say yet all that is lost.
    pub(crate) unknown: Vec<String>,
}

impl Losses {
    pub(crate) fn new(changes: BTreeMap<Key, Loss>) -> Losses {
        Losses {
            changes,
            ..Losses::default()
        }
    }

    /// Returns the words that name the resource `key` among those that are lost.
    fn words(&self, key: &Key) -> String {
        let same = self.changes.keys().filter(|it| short(it) == short(key));
        match same.count() {
            0 | 1 => short(key),
            _ => subject(key),
        }
    }

    /// Names each resource whose words are among `losing`, of which each must be known to be lost.
    pub(crate) fn name(&mut self, losing: &[String]) -> Result<(), Refusal> {
        for named in losing {
            let mut keys = self.changes.keys();
            let Some(key) = keys.find(|key| self.words(key) == *named || subject(key) == *named)
            else {
                if !self.unknown.is_empty() {
                    return Err(Refusal::Unknown(named.clone(), self.unknown.clone()));
                }
                let lost = self.changes.keys().map(|key| self.words(key)).collect();
                return Err(Refusal::Unlost(named.clone(), lost));
            };
            self.named.insert(key.clone());
        }
        Ok(())
    }

    /// Has the person at the terminal type the words of each resource that is not named yet.
    pub(crate) async fn ask(&mut self, machine: &Machine) -> Result<()> {
        for (key, Loss { what, .. }) in &self.changes {
            if self.named.contains(key) {
                continue;
            }
            let words = self.words(key);
            let prompt = format!("type `{words}` to lose {what}: ");
            let answer = machine.line(prompt, true).await?;
            if answer.ok_or(Refusal::Unasked)?.trim() != words {
                return Err(Refusal::Cancelled.into());
            }
            self.named.insert(key.clone());
        }
        Ok(())
    }

    /// Returns the key of each resource that is lost, if all are named.
    pub(crate) fn agreed(self) -> Result<BTreeSet<Key>, Refusal> {
        let unnamed = self.changes.keys().filter(|key| !self.named.contains(key));
        let unnamed: Vec<String> = unnamed.map(|key| self.words(key)).collect();
        match unnamed.is_empty() {
            true => Ok(self.changes.into_keys().collect()),
            false => Err(Refusal::Unnamed(unnamed)),
        }
    }
}

impl fmt::Display for Losses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (key, Loss { lines, what }) in &self.changes {
            lines.iter().try_for_each(|line| writeln!(f, "{line}"))?;
            if !self.named.contains(key) {
                let option = option(&self.words(key));
                let help = Line::help(format!("to lose {what}, deploy with `{option}`"));
                writeln!(f, "{help}")?;
            }
        }
        Ok(())
    }
}

/// Returns the option that names a resource by its `words`.
pub(crate) fn option(words: &str) -> String {
    format!("--losing \"{words}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOST: [&str; 5] = [
        "laptop/hypervisor/laptop/machine spare",
        "vm/github/acme/repository site",
        "vm/github/lab/repository site",
        "vm/google-cloud/acme/machine web",
        "vm/nixos/vm/system",
    ];

    /// The words of each, of which two have the same name.
    const WORDS: [&str; 5] = [
        "machine spare",
        "github acme: repository site",
        "github lab: repository site",
        "machine web",
        "system vm",
    ];

    fn losses(lost: &[&str]) -> Losses {
        let loss = |key: &&str| {
            let loss = Loss {
                lines: vec![Line::note(*key)],
                what: "what it holds".to_owned(),
            };
            (key.parse().expect("a key"), loss)
        };
        Losses::new(lost.iter().map(loss).collect())
    }

    fn named(lost: &[&str], losing: &[&str]) -> Result<Vec<String>, Refusal> {
        let mut losses = losses(lost);
        losses.name(&losing.iter().map(|&it| it.to_owned()).collect::<Vec<_>>())?;
        Ok(losses.agreed()?.iter().map(Key::to_string).collect())
    }

    #[test]
    fn what_is_lost_is_named_each_by_its_words() {
        assert_eq!(named(&LOST, &WORDS).expect("all are named"), LOST);
        let long = ["github acme: repository site"];
        for one in [&["repository site"], &long] {
            assert_eq!(named(&LOST[1..2], one).expect("it is named"), LOST[1..2]);
        }
        let refused = named(&LOST, &WORDS[1..]).expect_err("one is not named");
        let help = "pass `--losing \"machine spare\"` to lose it";
        assert_eq!(refused.help().as_deref(), Some(help));
        let nothing = named(&LOST, &[]).expect_err("none is named").help();
        let nothing = nothing.expect("it says how");
        let options = WORDS.map(|words| format!("--losing \"{words}\""));
        assert!(options.iter().all(|option| nothing.contains(option)));
    }

    #[test]
    fn words_that_nothing_lost_has_are_refused_with_those_that_are_lost() {
        for wrong in ["repository site", "github acme: repository sit", ""] {
            let refused = named(&LOST, &[WORDS[0], wrong]).expect_err("the words are wrong");
            assert!(matches!(&refused, Refusal::Unlost(named, _) if named == wrong));
            let help = refused.help().expect("it shows the words");
            assert!(WORDS.iter().all(|words| help.contains(words)), "{help}");
        }
    }

    #[test]
    fn a_loss_that_no_controller_has_shown_is_not_denied_while_one_cannot_say() {
        let mut losses = losses(&LOST[..1]);
        losses.unknown = vec!["google-cloud on vm".to_owned()];
        let refused = losses.name(&[WORDS[3].to_owned()]);
        let refused = refused.expect_err("nobody has shown it").to_string();
        let expected = "`machine web` cannot be named yet: google-cloud on vm cannot say what the deploy loses";
        assert_eq!(refused, expected);
        let shown = losses.name(&[WORDS[0].to_owned()]);
        shown.expect("what is shown is named all the same");
    }

    #[test]
    fn each_loss_is_shown_with_its_option_until_it_is_named() {
        let mut losses = losses(&[LOST[0], LOST[1], LOST[3]]);
        let names = [WORDS[0], WORDS[3]].map(str::to_owned);
        losses.name(&names).expect("both are lost");
        let shown = anstream::adapter::strip_str(&losses.to_string()).to_string();
        let expected = "\
            note: laptop/hypervisor/laptop/machine spare\n\
            note: vm/github/acme/repository site\n\
            help: to lose what it holds, deploy with `--losing \"repository site\"`\n\
            note: vm/google-cloud/acme/machine web\n";
        assert_eq!(shown, expected);
    }
}
