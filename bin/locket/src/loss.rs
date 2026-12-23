//! What a deploy loses that cannot be made again, such as a machine's disk. None of it is lost
//! until a person names the thing: at the prompt, or with `--losing`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::Result;
use schema::thing::{Change, Key};

use crate::diff::changed;
use crate::line::Line;
use crate::{Machine, Refusal};

#[derive(Debug, Default)]
pub(crate) struct Losses {
    changes: BTreeMap<Key, Change>,
    named: BTreeSet<Key>,
}

impl Losses {
    pub(crate) fn new(changes: BTreeMap<Key, Change>) -> Losses {
        Losses {
            changes,
            named: BTreeSet::new(),
        }
    }

    /// Names each thing whose key is among `losing`, of which each must be lost.
    pub(crate) fn name(&mut self, losing: &[String]) -> Result<(), Refusal> {
        for named in losing {
            let mut keys = self.changes.keys();
            let Some(key) = keys.find(|key| key.to_string() == *named) else {
                let lost = self.changes.keys().cloned().collect();
                return Err(Refusal::Unlost(named.clone(), lost));
            };
            self.named.insert(key.clone());
        }
        Ok(())
    }

    /// Has the person at the terminal type the key of each thing that is not named yet.
    pub(crate) async fn ask(&mut self, machine: &Machine) -> Result<()> {
        for (key, change) in &self.changes {
            if self.named.contains(key) {
                continue;
            }
            let what = change.loses.as_deref().unwrap_or_default();
            let prompt = format!("type `{key}` to lose {what}: ");
            let answer = machine.line(prompt, true).await?;
            if answer.ok_or(Refusal::Unasked)?.trim() != key.to_string() {
                return Err(Refusal::Cancelled.into());
            }
            self.named.insert(key.clone());
        }
        Ok(())
    }

    /// Returns the key of each thing that is lost, if all are named.
    pub(crate) fn agreed(self) -> Result<BTreeSet<Key>, Refusal> {
        let lost: BTreeSet<Key> = self.changes.into_keys().collect();
        let unnamed: Vec<Key> = lost.difference(&self.named).cloned().collect();
        match unnamed.is_empty() {
            true => Ok(lost),
            false => Err(Refusal::Unnamed(unnamed)),
        }
    }
}

impl fmt::Display for Losses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (key, change) in &self.changes {
            writeln!(f, "{}", changed(key, change))?;
            if !self.named.contains(key) {
                let help = format!(
                    "to lose it, deploy with `{}`; to keep it, put it back in the files",
                    option(key)
                );
                writeln!(f, "{}", Line::help(help))?;
            }
        }
        Ok(())
    }
}

/// Returns the option that names the thing `key`.
pub(crate) fn option(key: &Key) -> String {
    format!("--losing \"{key}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOST: [&str; 3] = [
        "laptop/hypervisor/laptop/machine spare",
        "vm/github/acme/repository site",
        "vm/google-cloud/acme/machine web",
    ];

    fn losses() -> Losses {
        let change = |key: &str| {
            let change = Change {
                from: Some("{}".to_owned()),
                to: None,
                loses: Some("what it holds".to_owned()),
            };
            (key.parse().expect("a key"), change)
        };
        Losses::new(LOST.map(change).into())
    }

    fn named(losing: &[&str]) -> Result<Vec<String>, Refusal> {
        let mut losses = losses();
        losses.name(&losing.iter().map(|&key| key.to_owned()).collect::<Vec<_>>())?;
        Ok(losses.agreed()?.iter().map(Key::to_string).collect())
    }

    #[test]
    fn what_is_lost_is_named_each_by_its_key() {
        assert_eq!(named(&LOST).expect("all are named"), LOST);
        let refused = named(&LOST[1..]).expect_err("one is not named");
        let help = "pass `--losing \"laptop/hypervisor/laptop/machine spare\"` to lose it";
        assert_eq!(refused.help().as_deref(), Some(help));
        let nothing = named(&[]).expect_err("none is named").help();
        let nothing = nothing.expect("it says how");
        assert!(
            LOST.iter()
                .all(|key| nothing.contains(&format!("--losing \"{key}\"")))
        );
    }

    #[test]
    fn a_key_that_nothing_lost_has_is_refused_with_those_that_are_lost() {
        for wrong in ["repository site", "vm/github/acme/repository sit", ""] {
            let refused = named(&[LOST[0], wrong]).expect_err("the key is wrong");
            assert!(matches!(&refused, Refusal::Unlost(named, _) if named == wrong));
            let help = refused.help().expect("it shows the keys");
            assert!(LOST.iter().all(|key| help.contains(key)), "{help}");
        }
    }

    #[test]
    fn each_loss_is_shown_with_its_option_until_it_is_named() {
        let mut losses = losses();
        losses
            .name(&[LOST[0].to_owned(), LOST[2].to_owned()])
            .expect("both are lost");
        let shown = anstream::adapter::strip_str(&losses.to_string()).to_string();
        let expected = "\
            - hypervisor laptop: machine spare, and what it holds\n\
            - github acme: repository site, and what it holds\n\
            help: to lose it, deploy with `--losing \"vm/github/acme/repository site\"`; to keep \
            it, put it back in the files\n\
            - google-cloud acme: machine web, and what it holds\n";
        assert_eq!(shown, expected);
    }
}
