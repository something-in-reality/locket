//! [`Book`]: what those who write notes to an app remember of them.

use std::collections::BTreeSet;

/// The notes written to one app, from outside: each that the app acknowledged, with its position,
/// and each that it may or may not have kept.
#[derive(Debug, Clone, Default)]
pub(crate) struct Book {
    /// Each note acknowledged, in the order in which they were, with its position.
    pub(crate) acknowledged: Vec<(u64, String)>,
    /// Each note tried.
    pub(crate) tried: BTreeSet<String>,
    /// The number of notes acknowledged that a restored backup does not have.
    pub(crate) lost: BTreeSet<u64>,
}

/// What an app shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shown {
    /// The revision of the app that answered.
    pub(crate) revision: u32,
    /// Each note, with its position.
    pub(crate) notes: Vec<(u64, String)>,
}

impl Shown {
    /// Reads what the app `notes` answers: its release, then a line for each note.
    ///
    /// # Panics
    ///
    /// Panics if `text` is not that.
    pub(crate) fn read(text: &str) -> Shown {
        let mut lines = text.lines();
        let release = lines.next().and_then(|line| line.strip_prefix("release "));
        let release = release.and_then(|release| release.parse().ok());
        let notes = lines.map(|line| {
            let (position, note) = line.split_once(' ').expect("a position and a note");
            (position.parse().expect("a position"), note.to_owned())
        });
        Shown {
            revision: release.expect("the app's release"),
            notes: notes.collect(),
        }
    }
}

impl Book {
    /// Returns why `shown` is not what the app must show to one who asks after every note of the
    /// book was acknowledged, if it is not: each acknowledged note is there, at its position; each
    /// note that is there was written, and is there once; and their positions rise.
    pub(crate) fn contradicts(&self, shown: &Shown) -> Option<String> {
        let kept: BTreeSet<&(u64, String)> = shown.notes.iter().collect();
        let must = |(position, _): &&(u64, String)| !self.lost.contains(position);
        for note in self.acknowledged.iter().filter(must) {
            if !kept.contains(note) {
                return Some(format!("the acknowledged note {note:?} is not there"));
            }
        }
        let mut texts = BTreeSet::new();
        for (position, text) in &shown.notes {
            if !self.tried.contains(text) {
                return Some(format!("nobody wrote the note `{text}` at {position}"));
            }
            if !texts.insert(text) {
                return Some(format!("the note `{text}` is there twice"));
            }
        }
        let rises = |notes: &[(u64, String)]| notes.is_sorted_by(|a, b| a.0 < b.0);
        if !rises(&shown.notes) {
            return Some(format!("the positions do not rise: {:?}", shown.notes));
        }
        if !rises(&self.acknowledged) {
            let last = self.acknowledged.last();
            return Some(format!("a position was given twice, or fell, by {last:?}"));
        }
        None
    }
}
