//! What the commands print: pure functions from the contract's types to [`Line`]s.
//!
//! A line is a [`Mark`], one symbol in its colour, and its text. `anstream` writes the colour,
//! and strips it where the stream is no terminal or `NO_COLOR` is set.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anstyle::{AnsiColor, Style};
use locket::declaration::{Component, Declaration, Host, Hosts, Source};
use locket::kernel::{State, Status};
use locket::nix::{self, Switch};
use zeroize::Zeroizing;

/// What a line says of its subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// `+`, green: new.
    New,
    /// `~`, yellow: changed.
    Change,
    /// `-`, red: removed.
    Remove,
    /// `=`, dimmed: unchanged.
    Same,
    /// `✓`, green: done.
    Done,
    /// `…`, dimmed: in progress.
    Working,
    /// `✗`, red: failed.
    Failed,
    /// `○`, dimmed: does not answer.
    Silent,
}

impl Mark {
    /// Returns the mark's symbol and style.
    fn glyph(self) -> (char, Style) {
        let (green, yellow, red) = (AnsiColor::Green, AnsiColor::Yellow, AnsiColor::Red);
        match self {
            Mark::New => ('+', green.on_default()),
            Mark::Change => ('~', yellow.on_default()),
            Mark::Remove => ('-', red.on_default()),
            Mark::Same => ('=', Style::new().dimmed()),
            Mark::Done => ('✓', green.on_default()),
            Mark::Working => ('…', Style::new().dimmed()),
            Mark::Failed => ('✗', red.on_default()),
            Mark::Silent => ('○', Style::new().dimmed()),
        }
    }
}

/// A line: a mark and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    /// What the line says of its subject.
    pub(crate) mark: Mark,
    /// The subject and what is said of it.
    pub(crate) text: String,
}

impl Line {
    /// Returns the line of `mark` and `text`.
    fn new(mark: Mark, text: impl Into<String>) -> Line {
        Line {
            mark,
            text: text.into(),
        }
    }
}

impl fmt::Display for Line {
    /// Writes the mark in its style, a space and the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (glyph, style) = self.mark.glyph();
        write!(f, "{style}{glyph}{style:#} {}", self.text)
    }
}

/// Returns `<count> <noun>`, the noun agreeing in number.
pub(crate) fn counted(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{count} {noun}s"),
    }
}

/// Returns the changes from `newest`, the declaration its topic holds, if any, to `declaration`:
/// each host and component new, removed or changed, by name, and how many are unchanged.
pub(crate) fn changes(newest: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let none = (BTreeMap::new(), BTreeMap::new());
    let (hosts, components) = match newest {
        Some(newest) => (&newest.hosts, &newest.components),
        None => (&none.0, &none.1),
    };
    let mut lines = Vec::new();
    let unchanged = [
        (
            compare("host", hosts, &declaration.hosts, host_changes, host_summary, &mut lines),
            "host",
        ),
        (
            compare(
                "component",
                components,
                &declaration.components,
                component_changes,
                placement,
                &mut lines,
            ),
            "component",
        ),
    ];
    if let Some(newest) = newest
        && newest.issuers != declaration.issuers
    {
        lines.push(Line::new(Mark::Change, "issuers"));
    }
    for (count, noun) in unchanged {
        if count > 0 {
            lines.push(Line::new(Mark::Same, format!("{} unchanged", counted(count, noun))));
        }
    }
    lines
}

/// Pushes to `lines` a line for each of `new` the `old` lacks, each of `old` the `new` lacks,
/// and each that differs, by name; returns how many are equal.
fn compare<T: PartialEq>(
    kind: &str,
    old: &BTreeMap<String, T>,
    new: &BTreeMap<String, T>,
    changed: fn(&T, &T) -> Vec<&'static str>,
    summary: fn(&T) -> String,
    lines: &mut Vec<Line>,
) -> usize {
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut unchanged = 0;
    for name in names {
        match (old.get(name), new.get(name)) {
            (None, Some(new)) => {
                lines.push(Line::new(Mark::New, format!("{kind} {name}: {}", summary(new))));
            }
            (Some(_), None) => lines.push(Line::new(Mark::Remove, format!("{kind} {name}"))),
            (Some(old), Some(new)) if old != new => {
                let fields = changed(old, new).join(", ");
                lines.push(Line::new(Mark::Change, format!("{kind} {name}: {fields}")));
            }
            _ => unchanged += 1,
        }
    }
    unchanged
}

/// Returns the names of the fields that differ between each pair.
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
    ])
}

/// Returns the fields of a component that differ.
fn component_changes(old: &Component, new: &Component) -> Vec<&'static str> {
    differing([
        ("source", old.source != new.source),
        ("world", old.world != new.world),
        ("hosts", old.hosts != new.hosts),
        ("names", old.names != new.names),
        ("access", old.access != new.access),
        ("settings", old.settings != new.settings),
        ("grants", old.grants != new.grants),
        ("memory", old.memory != new.memory),
    ])
}

/// Returns what a new host is: its platform, and what makes its machine.
fn host_summary(host: &Host) -> String {
    match &host.machine {
        Some(machine) => format!("{}, made by `{}`", host.platform.as_str(), machine.provider),
        None => host.platform.as_str().to_owned(),
    }
}

/// Returns where a new component runs.
fn placement(component: &Component) -> String {
    match &component.hosts {
        Hosts::Named(hosts) if hosts.is_empty() => "on no host".to_owned(),
        Hosts::Named(hosts) => format!("on {}", hosts.join(", ")),
        Hosts::Operator => "on the operator".to_owned(),
    }
}

/// What a deploy has observed of the hosts since it published.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The newest state of each derivation's build, by its store path.
    pub(crate) runs: BTreeMap<String, nix::State>,
    /// The newest switch of each host.
    pub(crate) switches: BTreeMap<String, Switch>,
    /// What each host's kernel last answered it runs; `None` for one that did not answer.
    pub(crate) statuses: BTreeMap<String, Option<Status>>,
}

/// Returns the progress of each host of `declaration`, published at the offset `published`,
/// toward running its system and its components: [`Mark::Done`] where it does,
/// [`Mark::Failed`] where its build failed or its switch reverted, and else what it waits for.
pub(crate) fn progress(
    declaration: &Declaration,
    published: u64,
    observed: &Observed,
) -> Vec<(String, Line)> {
    declaration
        .hosts
        .iter()
        .map(|(name, host)| {
            let line = host_progress(declaration, published, observed, name, host);
            (name.clone(), line)
        })
        .collect()
}

/// Returns the progress of the host `name`.
fn host_progress(
    declaration: &Declaration,
    published: u64,
    observed: &Observed,
    name: &str,
    host: &Host,
) -> Line {
    let line = |mark, text: String| Line::new(mark, format!("{name}: {text}"));
    let switched = match &host.system {
        None => false,
        Some(system) => match observed.runs.get(&system.path) {
            None => return line(Mark::Working, "waiting for the build of its system".into()),
            Some(nix::State::Building { host }) => {
                return line(Mark::Working, format!("building its system on `{host}`"));
            }
            Some(nix::State::Failed { host, reason }) => {
                let text = format!("the build of its system failed on `{host}`: {reason}");
                return line(Mark::Failed, text);
            }
            Some(nix::State::Built { outputs, .. }) => {
                let Some(out) = outputs.get("out") else {
                    return line(Mark::Failed, "its system has no output `out`".into());
                };
                match observed.switches.get(name) {
                    Some(switch) if switch.system == *out => match &switch.result {
                        None => return line(Mark::Working, format!("switching to {out}")),
                        Some(Err(reason)) => {
                            let text = format!("its switch to {out} reverted: {reason}");
                            return line(Mark::Failed, text);
                        }
                        Some(Ok(())) => true,
                    },
                    _ => return line(Mark::Working, format!("waiting to switch to {out}")),
                }
            }
        },
    };
    let placed: Vec<(&String, &Component)> = declaration
        .components
        .iter()
        .filter(|(_, component)| {
            matches!(&component.hosts, Hosts::Named(hosts) if hosts.iter().any(|on| on == name))
        })
        .collect();
    let status = match observed.statuses.get(name) {
        None => return line(Mark::Working, "waiting for its kernel".into()),
        Some(None) => return line(Mark::Silent, "silent".into()),
        Some(Some(status)) => status,
    };
    if status.declaration.is_none_or(|offset| offset < published) {
        return line(Mark::Working, "waiting for it to read the declaration".into());
    }
    for (component, stated) in &placed {
        let running = status
            .components
            .iter()
            .find(|running| running.name == **component);
        let waiting = match running.map(|running| &running.state) {
            Some(State::Running) => continue,
            None => format!("waiting for `{component}`"),
            Some(State::Waiting(reason)) => format!("`{component}` is waiting: {reason}"),
            Some(State::Restarting(reason)) => format!("`{component}` is restarting: {reason}"),
        };
        if let Source::Derivation(derivation) = &stated.source
            && let Some(nix::State::Failed { host, reason }) = observed.runs.get(&derivation.path)
        {
            let text = format!("the build of `{component}` failed on `{host}`: {reason}");
            return line(Mark::Failed, text);
        }
        return line(Mark::Working, waiting);
    }
    let components = counted(placed.len(), "component");
    let text = match (switched, placed.is_empty()) {
        (true, true) => "runs its system".to_owned(),
        (true, false) => format!("runs its system and {components}"),
        (false, true) => "runs nothing".to_owned(),
        (false, false) => format!("runs {components}"),
    };
    line(Mark::Done, text)
}

/// Returns what each host of `declaration` runs: its kernel's answer, or silence, beside its
/// newest switch; then each component of its that does not run.
pub(crate) fn status(
    declaration: &Declaration,
    statuses: &BTreeMap<String, Option<Status>>,
    switches: &BTreeMap<String, Switch>,
) -> Vec<Line> {
    let mut lines = Vec::new();
    for name in declaration.hosts.keys() {
        let Some(Some(status)) = statuses.get(name) else {
            lines.push(Line::new(Mark::Silent, format!("{name}: silent")));
            continue;
        };
        let mut mark = Mark::Done;
        let applied = match status.declaration {
            Some(offset) => format!("declaration {offset}"),
            None => "no declaration from the log".to_owned(),
        };
        let running = status
            .components
            .iter()
            .filter(|component| component.state == State::Running)
            .count();
        let mut text = format!(
            "{name}: {}, {applied}, {running} of {} running",
            status.version,
            counted(status.components.len(), "component"),
        );
        if let Some(switch) = switches.get(name) {
            let system = &switch.system;
            text.push_str(&match &switch.result {
                Some(Ok(())) => format!(", system {system}"),
                None => {
                    mark = Mark::Working;
                    format!(", switching to {system}")
                }
                Some(Err(reason)) => {
                    mark = Mark::Failed;
                    format!(", its switch to {system} reverted: {reason}")
                }
            });
        }
        let mut below = Vec::new();
        for component in &status.components {
            let (state, reason) = match &component.state {
                State::Running => continue,
                State::Waiting(reason) => (Mark::Working, format!("is waiting: {reason}")),
                State::Restarting(reason) => (Mark::Failed, format!("is restarting: {reason}")),
            };
            if mark == Mark::Done || state == Mark::Failed {
                mark = state;
            }
            below.push(Line::new(state, format!("{name}: `{}` {reason}", component.name)));
        }
        lines.push(Line::new(mark, text));
        lines.extend(below);
    }
    lines
}

/// The words of a key on each line of [`words`].
const ROW: usize = 6;

/// Returns `words`, separated by spaces, as lines of [`ROW`] words numbered from 1.
pub(crate) fn words(words: &str) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::new());
    for (index, word) in words.split(' ').enumerate() {
        let column = index % ROW;
        if column > 0 {
            text.push(' ');
        }
        text.push_str(&format!("{:>2} {word:<8}", index + 1));
        if column == ROW - 1 {
            while text.ends_with(' ') {
                text.pop();
            }
            text.push('\n');
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use expect_test::{Expect, expect};
    use locket::declaration::{Grants, Machine, Platform};
    use locket::kernel;
    use locket::{Blob, Hash};

    use super::*;

    /// Returns `lines` as text, without colour.
    fn plain<'a>(lines: impl IntoIterator<Item = &'a Line>) -> String {
        lines
            .into_iter()
            .map(|line| format!("{}\n", anstream::adapter::strip_str(&line.to_string())))
            .collect()
    }

    fn check(lines: &[Line], expected: Expect) {
        expected.assert_eq(&plain(lines));
    }

    fn blob(content: &[u8]) -> Blob {
        Blob {
            hash: Hash::of(content),
            size: content.len() as u64,
            media_type: "application/wasm".to_owned(),
        }
    }

    fn component(hosts: Hosts) -> Component {
        Component {
            source: Source::Blob(blob(b"log")),
            world: Vec::new(),
            hosts,
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    fn system() -> nix::Derivation {
        nix::Derivation {
            path: "/nix/store/a-system.drv".to_owned(),
            platform: Platform::Aarch64Linux,
            closure: blob(b"closure"),
        }
    }

    /// A locket of the host `exeter`, which runs `log` and `blob`, and `cloudflare` in the
    /// operator.
    fn declaration() -> Declaration {
        let exeter = Host {
            id: [1; 32],
            platform: Platform::Aarch64Linux,
            system: Some(system()),
            machine: None,
        };
        let on = || Hosts::Named(vec!["exeter".to_owned()]);
        Declaration {
            locket: "home".to_owned(),
            hosts: BTreeMap::from([("exeter".to_owned(), exeter)]),
            components: BTreeMap::from([
                ("log".to_owned(), component(on())),
                ("blob".to_owned(), component(on())),
                ("cloudflare".to_owned(), component(Hosts::Operator)),
            ]),
            issuers: Vec::new(),
        }
    }

    // A first declaration is every host and component new; a later one names what changed, by
    // the fields that differ, and counts what did not.
    #[test]
    fn changes_name_each_host_and_component_by_what_differs() {
        let first = declaration();
        check(
            &changes(None, &first),
            expect![[r#"
                + host exeter: aarch64-linux
                + component blob: on exeter
                + component cloudflare: on the operator
                + component log: on exeter
            "#]],
        );

        let mut next = first.clone();
        let rome = Host {
            id: [2; 32],
            platform: Platform::X86_64Linux,
            system: None,
            machine: Some(Machine {
                provider: "google-cloud".to_owned(),
                settings: BTreeMap::new(),
            }),
        };
        next.hosts.insert("rome".to_owned(), rome);
        next.components.remove("cloudflare");
        let log = next.components.get_mut("log").expect("log");
        log.hosts = Hosts::Named(vec!["exeter".to_owned(), "rome".to_owned()]);
        log.memory = 2 << 20;
        check(
            &changes(Some(&first), &next),
            expect![[r#"
                + host rome: x86_64-linux, made by `google-cloud`
                - component cloudflare
                ~ component log: hosts, memory
                = 1 host unchanged
                = 1 component unchanged
            "#]],
        );
        check(
            &changes(Some(&first), &first),
            expect![[r#"
                = 1 host unchanged
                = 3 components unchanged
            "#]],
        );
    }

    fn status(declaration: Option<u64>, states: &[(&str, State)]) -> Status {
        Status {
            host: "exeter".to_owned(),
            version: "1.0.0".to_owned(),
            declaration,
            components: states
                .iter()
                .map(|(name, state)| kernel::Component {
                    name: (*name).to_owned(),
                    hash: None,
                    state: state.clone(),
                })
                .collect(),
        }
    }

    fn built() -> nix::State {
        nix::State::Built {
            outputs: BTreeMap::from([("out".to_owned(), "/nix/store/b-system".to_owned())]),
            closure: blob(b"built"),
            nars: Vec::new(),
            component: None,
        }
    }

    fn switch(result: Option<Result<(), String>>) -> Switch {
        Switch {
            host: "exeter".to_owned(),
            system: "/nix/store/b-system".to_owned(),
            result,
        }
    }

    // A host goes from its build through its switch to its kernel's answer, each step a line;
    // it is done once it runs its system and each component on the published declaration.
    #[test]
    fn progress_follows_a_host_from_its_build_to_its_components() {
        let declaration = declaration();
        let mut observed = Observed::default();
        let mut seen = Vec::new();
        let mut look = |observed: &Observed| {
            let progress = progress(&declaration, 7, observed);
            seen.push(progress[0].1.clone());
        };
        look(&observed);
        observed.runs.insert(
            system().path,
            nix::State::Building {
                host: "exeter".to_owned(),
            },
        );
        look(&observed);
        observed.runs.insert(system().path, built());
        look(&observed);
        observed.switches.insert("exeter".to_owned(), switch(None));
        look(&observed);
        observed
            .switches
            .insert("exeter".to_owned(), switch(Some(Ok(()))));
        look(&observed);
        observed.statuses.insert("exeter".to_owned(), None);
        look(&observed);
        let waiting = State::Waiting("blob 00".to_owned());
        let answer = status(Some(7), &[("blob", State::Running), ("log", waiting)]);
        observed.statuses.insert("exeter".to_owned(), Some(answer));
        look(&observed);
        let answer = status(Some(7), &[("blob", State::Running), ("log", State::Running)]);
        observed.statuses.insert("exeter".to_owned(), Some(answer));
        look(&observed);
        check(
            &seen,
            expect![[r#"
                … exeter: waiting for the build of its system
                … exeter: building its system on `exeter`
                … exeter: waiting to switch to /nix/store/b-system
                … exeter: switching to /nix/store/b-system
                … exeter: waiting for its kernel
                ○ exeter: silent
                … exeter: `log` is waiting: blob 00
                ✓ exeter: runs its system and 2 components
            "#]],
        );
    }

    // A failed build and a reverted switch each fail the host, with the reason.
    #[test]
    fn progress_fails_on_a_failed_build_or_a_reverted_switch() {
        let declaration = declaration();
        let mut observed = Observed::default();
        let failed = nix::State::Failed {
            host: "exeter".to_owned(),
            reason: "error: builder failed".to_owned(),
        };
        observed.runs.insert(system().path, failed);
        let first = progress(&declaration, 7, &observed);
        observed.runs.insert(system().path, built());
        let reverted = switch(Some(Err("unit failed".to_owned())));
        observed.switches.insert("exeter".to_owned(), reverted);
        let second = progress(&declaration, 7, &observed);
        check(
            &[first[0].1.clone(), second[0].1.clone()],
            expect![[r#"
                ✗ exeter: the build of its system failed on `exeter`: error: builder failed
                ✗ exeter: its switch to /nix/store/b-system reverted: unit failed
            "#]],
        );
    }

    // A host that answers shows its version, declaration and components beside its switch, and
    // each component that does not run below it; one that does not answer is silent.
    #[test]
    fn status_shows_each_host_beside_its_switch() {
        let mut declaration = declaration();
        let mut rome = declaration.hosts["exeter"].clone();
        rome.id = [2; 32];
        declaration.hosts.insert("rome".to_owned(), rome);
        let restarting = State::Restarting("trapped".to_owned());
        let answer = status(Some(7), &[("blob", State::Running), ("log", restarting)]);
        let statuses = BTreeMap::from([
            ("exeter".to_owned(), Some(answer)),
            ("rome".to_owned(), None),
        ]);
        let switches = BTreeMap::from([("exeter".to_owned(), switch(Some(Ok(()))))]);
        check(
            &super::status(&declaration, &statuses, &switches),
            expect![[r#"
                ✗ exeter: 1.0.0, declaration 7, 1 of 2 components running, system /nix/store/b-system
                ✗ exeter: `log` is restarting: trapped
                ○ rome: silent
            "#]],
        );
    }

    // The 24 words print as four rows of six, numbered.
    #[test]
    fn words_print_as_numbered_rows() {
        let words: Vec<String> = (1..=24).map(|n| format!("w{n}")).collect();
        expect![[r#"
             1 w1        2 w2        3 w3        4 w4        5 w5        6 w6
             7 w7        8 w8        9 w9       10 w10      11 w11      12 w12
            13 w13      14 w14      15 w15      16 w16      17 w17      18 w18
            19 w19      20 w20      21 w21      22 w22      23 w23      24 w24
        "#]]
        .assert_eq(&super::words(&words.join(" ")));
    }
}
