//! What the commands print: pure functions from the contract's types to [`Line`]s.
//!
//! A line is a [`Mark`], one symbol in its colour, and its text. `anstream` writes the colour,
//! and strips it where the stream is no terminal or `NO_COLOR` is set.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anstyle::{AnsiColor, Style};
use manifest::{Note, Pending};
use schema::declaration::{Component, Declaration, Grants, Host, Mode, Source};
use schema::deploy::Derivation;
use schema::kernel::{Diagnostic, State, Status};
use schema::nix::{Stage, Switch};
use schema::provider::{account, dns, machine};
use schema::{Keep, Name};
use zeroize::Zeroizing;

/// What a line says of its subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// `+`, green: new.
    New,
    /// `~`, yellow: changed.
    Change,
    /// `±`, yellow: replaced.
    Replace,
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
    /// `!`, yellow: a note, which changes nothing.
    Note,
}

impl Mark {
    /// Returns the mark's symbol and style.
    fn glyph(self) -> (char, Style) {
        let (green, yellow, red) = (AnsiColor::Green, AnsiColor::Yellow, AnsiColor::Red);
        match self {
            Mark::New => ('+', green.on_default()),
            Mark::Change => ('~', yellow.on_default()),
            Mark::Replace => ('±', yellow.on_default()),
            Mark::Remove => ('-', red.on_default()),
            Mark::Same => ('=', Style::new().dimmed()),
            Mark::Done => ('✓', green.on_default()),
            Mark::Working => ('…', Style::new().dimmed()),
            Mark::Failed => ('✗', red.on_default()),
            Mark::Silent => ('○', Style::new().dimmed()),
            Mark::Note => ('!', yellow.on_default()),
        }
    }
}

/// A line: a mark and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// What the line says of its subject.
    pub mark: Mark,
    /// The subject and what is said of it.
    pub text: String,
}

impl Line {
    /// Returns the line of `mark` and `text`.
    pub fn new(mark: Mark, text: impl Into<String>) -> Line {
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
pub fn counted(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{count} {noun}s"),
    }
}

/// Returns the changes from `running`, the declaration the hosts run, if any, to `declaration`:
/// each host, component and topic new, removed or changed, by name, the store hosts where they
/// change, and how many are unchanged. Serials are not compared.
pub fn changes(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let none = empty(declaration);
    let running = running.unwrap_or(&none);
    let mut lines = Vec::new();
    let hosts = compare(
        "host",
        &running.hosts,
        &declaration.hosts,
        host_changes,
        host_summary,
        &mut lines,
    );
    let components = compare(
        "component",
        &running.components,
        &declaration.components,
        component_changes,
        placement,
        &mut lines,
    );
    let topics = compare(
        "topic",
        &running.topics,
        &declaration.topics,
        |_, _| vec!["keep"],
        keep,
        &mut lines,
    );
    if running.stores != declaration.stores {
        lines.push(Line::new(
            Mark::Change,
            format!("stores: {}", declaration.stores.join(", ")),
        ));
    }
    if running.edges != declaration.edges {
        lines.push(Line::new(
            Mark::Change,
            format!("edges: {}", declaration.edges.join(", ")),
        ));
    }
    lines.extend(names(running, declaration));
    for (count, noun) in [
        (hosts, "host"),
        (components, "component"),
        (topics, "topic"),
    ] {
        if count > 0 {
            lines.push(Line::new(
                Mark::Same,
                format!("{} unchanged", counted(count, noun)),
            ));
        }
    }
    lines
}

/// Returns a line for each name a host serves that is new, changed or removed from `running` to
/// `declaration`: the name, its host, and each public port to the port of the host it reaches,
/// `name mail.example.org on exeter: 25 → 10025, 443 → 10443`.
fn names(running: &Declaration, declaration: &Declaration) -> Vec<Line> {
    let served = |held: &Declaration| -> BTreeMap<(String, Name), BTreeMap<u16, u16>> {
        held.hosts
            .iter()
            .flat_map(|(host, stated)| {
                stated
                    .network
                    .iter()
                    .map(|(name, ports)| ((name.clone(), host.clone()), ports.clone()))
            })
            .collect()
    };
    let (old, new) = (served(running), served(declaration));
    let line = |mark: Mark, (name, host): &(String, Name), ports: &BTreeMap<u16, u16>| {
        let ports: Vec<String> = ports
            .iter()
            .map(|(port, to)| format!("{port} → {to}"))
            .collect();
        Line::new(mark, format!("name {name} on {host}: {}", ports.join(", ")))
    };
    let keys: BTreeSet<&(String, Name)> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    for key in keys {
        match (old.get(key), new.get(key)) {
            (None, Some(ports)) => lines.push(line(Mark::New, key, ports)),
            (Some(ports), None) => lines.push(line(Mark::Remove, key, ports)),
            (Some(held), Some(ports)) if held != ports => {
                lines.push(line(Mark::Change, key, ports));
            }
            _ => {}
        }
    }
    lines
}

/// Returns a declaration of the locket of `like` that states nothing.
fn empty(like: &Declaration) -> Declaration {
    Declaration {
        locket: like.locket.clone(),
        serial: 0,
        hosts: BTreeMap::new(),
        stores: like.stores.clone(),
        edges: like.edges.clone(),
        components: BTreeMap::new(),
        topics: BTreeMap::new(),
    }
}

/// Pushes to `lines` a line for each of `new` the `old` lacks, each of `old` the `new` lacks,
/// and each that differs, by name; returns how many are equal.
fn compare<K: Ord + fmt::Display, T: PartialEq>(
    kind: &str,
    old: &BTreeMap<K, T>,
    new: &BTreeMap<K, T>,
    changed: fn(&T, &T) -> Vec<&'static str>,
    summary: fn(&T) -> String,
    lines: &mut Vec<Line>,
) -> usize {
    let names: BTreeSet<&K> = old.keys().chain(new.keys()).collect();
    let mut unchanged = 0;
    for name in names {
        match (old.get(name), new.get(name)) {
            (None, Some(new)) => {
                lines.push(Line::new(
                    Mark::New,
                    format!("{kind} {name}: {}", summary(new)),
                ));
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

/// Returns the names of the fields that differ.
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
        ("network", old.network != new.network),
    ])
}

/// Returns the fields of a component that differ.
fn component_changes(old: &Component, new: &Component) -> Vec<&'static str> {
    differing([
        ("source", old.source != new.source),
        ("world", old.world != new.world),
        ("hosts", old.hosts != new.hosts),
        ("names", old.names != new.names),
        ("settings", old.settings != new.settings),
        ("grants", old.grants != new.grants),
        ("memory", old.memory != new.memory),
    ])
}

/// Returns what a new host is: its platform, and what makes its machine with the settings the
/// file states for it.
fn host_summary(host: &Host) -> String {
    match &host.machine {
        Some(machine) => format!(
            "{}, made by `{}` {}",
            host.platform.as_str(),
            machine.provider,
            machine.settings
        ),
        None => host.platform.as_str().to_owned(),
    }
}

/// Returns where a new component runs.
fn placement(component: &Component) -> String {
    match component.hosts.as_slice() {
        [] => "on no host".to_owned(),
        hosts => format!("on {}", hosts.join(", ")),
    }
}

/// Returns what a topic keeps.
fn keep(keep: &Keep) -> String {
    match keep {
        Keep::Every => "keeps every event".to_owned(),
        Keep::Newest => "keeps the newest of each key".to_owned(),
        Keep::Period(seconds) => format!("keeps {} days", seconds / (24 * 60 * 60)),
    }
}

/// Returns a line for each WebAssembly component of `declaration` and what its imports reach:
/// new where `running` lacks it, changed where its grants differ.
pub fn grants(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let webassembly = declaration
        .components
        .iter()
        .filter(|(_, component)| component.source != Source::Native);
    webassembly
        .map(|(name, component)| {
            let held = running.and_then(|running| running.components.get(name));
            let mark = match held {
                None => Mark::New,
                Some(held) if held.grants != component.grants => Mark::Change,
                Some(_) => Mark::Same,
            };
            Line::new(
                mark,
                format!("{name} reaches {}", reached(&component.grants)),
            )
        })
        .collect()
}

/// Returns what `grants` reach, each kind after its name, or `nothing`.
fn reached(grants: &Grants) -> String {
    let mode = |mode: &Mode| match mode {
        Mode::Read => "read",
        Mode::Write => "write",
    };
    let listed = |items: Vec<String>| items.join(", ");
    let mut parts = Vec::new();
    if !grants.filesystem.is_empty() {
        let paths = grants
            .filesystem
            .iter()
            .map(|(path, how)| format!("{path} {}", mode(how)));
        parts.push(format!("filesystem {}", listed(paths.collect())));
    }
    if grants.state {
        parts.push("state".to_owned());
    }
    if !grants.sockets.listen.is_empty() {
        parts.push(format!(
            "listen {}",
            listed(grants.sockets.listen.iter().map(u16::to_string).collect())
        ));
    }
    if !grants.sockets.loopback.is_empty() {
        parts.push(format!(
            "loopback {}",
            listed(grants.sockets.loopback.iter().map(u16::to_string).collect())
        ));
    }
    if !grants.sockets.connect.is_empty() {
        parts.push(format!("connect {}", grants.sockets.connect.join(", ")));
    }
    if !grants.http.is_empty() {
        parts.push(format!("http {}", grants.http.join(", ")));
    }
    if !grants.proc.is_empty() {
        parts.push(format!("proc {}", grants.proc.join(", ")));
    }
    if grants.key {
        parts.push("key".to_owned());
    }
    if !grants.topics.is_empty() {
        let topics = grants.topics.iter().map(|(topic, uses)| {
            let uses: Vec<String> = uses.iter().map(ToString::to_string).collect();
            format!("{topic} {}", uses.join("+"))
        });
        parts.push(format!("topics {}", listed(topics.collect())));
    }
    if !grants.containers.is_empty() {
        let containers = grants
            .containers
            .iter()
            .map(|(name, how)| format!("{name} {}", mode(how)));
        parts.push(format!("containers {}", listed(containers.collect())));
    }
    if parts.is_empty() {
        "nothing".to_owned()
    } else {
        parts.join("; ")
    }
}

/// A change of a provider's plan, or the outcome of one, as a line shows it.
pub trait Planned {
    /// Returns what the line says of the resource.
    fn mark(&self) -> Mark;
    /// Returns the resource, or what became of it.
    fn subject(&self) -> String;
}

/// Implements [`Planned`] for a package's `change`, with its case `$replace` where it has one,
/// and its `outcome`.
macro_rules! planned {
    ($package:ident $(, $replace:ident)?) => {
        impl Planned for $package::Change {
            fn mark(&self) -> Mark {
                match self {
                    $package::Change::Create(_) => Mark::New,
                    $package::Change::Update(_) => Mark::Change,
                    $($package::Change::$replace(_) => Mark::Replace,)?
                    $package::Change::Delete(_) => Mark::Remove,
                }
            }

            fn subject(&self) -> String {
                match self {
                    $package::Change::Create(resource) | $package::Change::Delete(resource) => {
                        resource.to_string()
                    }
                    $package::Change::Update(update) $(| $package::Change::$replace(update))? => {
                        format!("{} -> {}", update.from, update.to)
                    }
                }
            }
        }

        impl Planned for $package::Outcome {
            fn mark(&self) -> Mark {
                match self {
                    $package::Outcome::Made(_) | $package::Outcome::Deleted => Mark::Done,
                    $package::Outcome::Failed(_) => Mark::Failed,
                }
            }

            fn subject(&self) -> String {
                self.to_string()
            }
        }
    };
}

planned!(machine, Replace);
planned!(dns);
planned!(account);

/// Returns a line for each change of the plan of `provider`: none where it changes nothing.
pub fn plan<C: Planned>(provider: &str, changes: &[C]) -> Vec<Line> {
    changes
        .iter()
        .map(|change| Line::new(change.mark(), format!("{provider}: {}", change.subject())))
        .collect()
}

/// Returns the line of a name whose record its vendor makes once the host it points at is made:
/// the host is named in place of its address.
pub fn pending(pending: &Pending) -> Line {
    Line::new(
        Mark::New,
        format!(
            "{}: {} -> {}, once it is made",
            pending.vendor, pending.name, pending.host
        ),
    )
}

/// Returns the line of the outcome of a change `provider` made.
pub fn outcome<O: Planned>(provider: &str, outcome: &O) -> Line {
    Line::new(outcome.mark(), format!("{provider}: {}", outcome.subject()))
}

/// Returns the line of `note`, a note of the files.
pub fn note(note: &Note) -> Line {
    Line::new(Mark::Note, note.to_string())
}

/// Returns a line for each derivation of `unbuilt` the deploy builds, by what it is the
/// derivation of: `system of exeter`, `component site`.
pub fn builds(unbuilt: &[(String, Derivation)]) -> Vec<Line> {
    let line = |(of, derivation): &(String, Derivation)| {
        Line::new(
            Mark::New,
            format!("build {of}: {} on {}", derivation.path, derivation.platform),
        )
    };
    unbuilt.iter().map(line).collect()
}

/// Returns the line of a host's switch: done, failed, or how far it is.
pub(crate) fn switch(switch: &Switch) -> (Mark, String) {
    let system = &switch.system;
    match &switch.stage {
        Stage::Done(Ok(())) => (Mark::Done, format!("system {system}")),
        Stage::Done(Err(reason)) => (
            Mark::Failed,
            format!("its switch to {system} reverted: {reason}"),
        ),
        Stage::Substituting => (Mark::Working, format!("substituting {system}")),
        Stage::Switching => (Mark::Working, format!("switching to {system}")),
        Stage::Rebooting { .. } => (Mark::Working, format!("rebooting into {system}")),
        Stage::Confirming => (Mark::Working, format!("confirming {system}")),
    }
}

/// Returns what each host of `declaration` runs: its kernel's status, or silence, beside its
/// newest switch; then each component of its that does not run; and, where `long`, the system
/// the declaration names of it.
pub fn status(
    declaration: &Declaration,
    statuses: &BTreeMap<Name, Status>,
    switches: &BTreeMap<Name, Switch>,
    long: bool,
) -> Vec<Line> {
    let mut lines = Vec::new();
    for (name, host) in &declaration.hosts {
        let system = host
            .system
            .as_ref()
            .filter(|_| long)
            .map(|system| Line::new(Mark::Same, format!("{name}: system {system}")));
        let Some(status) = statuses.get(name) else {
            lines.push(Line::new(Mark::Silent, format!("{name}: silent")));
            lines.extend(system);
            continue;
        };
        let mut mark = Mark::Done;
        let serial = match status.serial {
            Some(serial) if serial == declaration.serial => format!("serial {serial}"),
            Some(serial) => {
                mark = Mark::Working;
                format!("serial {serial} of {}", declaration.serial)
            }
            None => {
                mark = Mark::Working;
                "no declaration".to_owned()
            }
        };
        let running = status
            .components
            .values()
            .filter(|state| **state == State::Running)
            .count();
        let total = counted(status.components.len(), "component");
        let mut text = format!(
            "{name}: {}, {serial}, {running} of {total} running",
            status.version
        );
        if let Some(switch) = switches.get(name) {
            let (switched, said) = self::switch(switch);
            text.push_str(&format!(", {said}"));
            if switched != Mark::Done {
                mark = switched;
            }
        }
        let mut below = Vec::new();
        for (component, state) in &status.components {
            let (state, reason) = match state {
                State::Running => continue,
                State::Waiting(reason) => (Mark::Working, format!("is waiting: {reason}")),
                State::Restarting(reason) => (Mark::Failed, format!("is restarting: {reason}")),
            };
            if mark == Mark::Done || state == Mark::Failed {
                mark = state;
            }
            below.push(Line::new(state, format!("{name}: `{component}` {reason}")));
        }
        lines.push(Line::new(mark, text));
        lines.extend(below);
        lines.extend(system);
    }
    lines
}

/// Returns a line a component wrote to standard error, which the log took at `time`: the time to
/// the second, the component and the line.
pub fn diagnostic(time: jiff::Timestamp, diagnostic: &Diagnostic) -> String {
    format!("{time:.0} {}: {}", diagnostic.component, diagnostic.line)
}

/// The words of a key on each line of [`words`].
const ROW: usize = 6;

/// Returns `words`, separated by spaces, as lines of [`ROW`] words numbered from 1.
pub fn words(words: &str) -> Zeroizing<String> {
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
    use schema::Hash;
    use schema::blob::Object;
    use schema::declaration::{Machine, Platform, Use, World};
    use schema::nix::StorePath;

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

    fn component(hosts: &[&str]) -> Component {
        Component {
            source: Source::Blob(Object {
                hash: Hash([1; 32]),
                size: 1,
            }),
            world: World::default(),
            hosts: hosts
                .iter()
                .map(|&host| host.parse().expect("a name"))
                .collect(),
            names: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    fn host() -> Host {
        Host {
            id: iroh_base::SecretKey::from_bytes(&[1; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform: Platform::Aarch64Linux,
            system: None,
            machine: None,
            network: BTreeMap::new(),
        }
    }

    /// A locket of the host `exeter`, which runs `site` and `log`.
    fn declaration() -> Declaration {
        let mut log = component(&["exeter"]);
        log.source = Source::Native;
        Declaration {
            locket: Name::from_static("home"),
            serial: 1,
            hosts: BTreeMap::from([(Name::from_static("exeter"), host())]),
            stores: vec![Name::from_static("exeter")],
            edges: Vec::new(),
            components: BTreeMap::from([
                (Name::from_static("log"), log),
                (Name::from_static("site"), component(&["exeter"])),
            ]),
            topics: BTreeMap::from([(schema::Topic::from_static("site:visit@1"), Keep::Newest)]),
        }
    }

    // A first declaration is every host, component and topic new; a later one names what
    // changed, by the fields that differ, and counts what did not; serials are not compared.
    #[test]
    fn changes_name_each_host_and_component_by_what_differs() {
        let first = declaration();
        check(
            &changes(None, &first),
            expect![[r#"
                + host exeter: aarch64-linux
                + component log: on exeter
                + component site: on exeter
                + topic site:visit@1: keeps the newest of each key
            "#]],
        );
        let mut next = first.clone();
        next.serial = 2;
        let machine = Machine {
            provider: Name::from_static("google-cloud"),
            settings: r#"{ zone = "europe-west4-a", disk = "50GiB" }"#.into(),
        };
        next.hosts.insert(
            Name::from_static("rome"),
            Host {
                id: iroh_base::SecretKey::from_bytes(&[2; 32])
                    .public()
                    .to_string()
                    .parse()
                    .expect("an endpoint id is a host's id"),
                machine: Some(machine),
                ..host()
            },
        );
        next.components.remove("log");
        next.edges = vec![Name::from_static("exeter")];
        let exeter = next.hosts.get_mut("exeter").expect("exeter");
        exeter.network = BTreeMap::from([(
            "mail.example.org".to_owned(),
            BTreeMap::from([(25, 10025), (443, 10443)]),
        )]);
        let site = next.components.get_mut("site").expect("site");
        site.hosts.push(Name::from_static("rome"));
        site.memory = 2 << 20;
        check(
            &changes(Some(&first), &next),
            expect![[r#"
                ~ host exeter: network
                + host rome: aarch64-linux, made by `google-cloud` { zone = "europe-west4-a", disk = "50GiB" }
                - component log
                ~ component site: hosts, memory
                ~ edges: exeter
                + name mail.example.org on exeter: 25 → 10025, 443 → 10443
                = 1 topic unchanged
            "#]],
        );
        let mut same = first.clone();
        same.serial = 2;
        check(
            &changes(Some(&first), &same),
            expect![[r#"
                = 1 host unchanged
                = 2 components unchanged
                = 1 topic unchanged
            "#]],
        );
    }

    // Each WebAssembly component is shown with what each of its imports reaches.
    #[test]
    fn grants_show_what_each_component_reaches() {
        let mut declaration = declaration();
        let site = declaration.components.get_mut("site").expect("site");
        site.grants.filesystem.insert("/locket".into(), Mode::Read);
        site.grants.proc.push("nix".into());
        site.grants.topics.insert(
            schema::Topic::from_static("site:visit@1"),
            [Use::Produce, Use::Read].into(),
        );
        site.grants.sockets.listen.push(5000);
        check(
            &grants(None, &declaration),
            expect![[r#"
                + site reaches filesystem /locket read; listen 5000; proc nix; topics site:visit@1 produce+read
            "#]],
        );
    }

    // A plan is a line for each change, a replacement's as `±`, and no line where the provider
    // changes nothing.
    #[test]
    fn a_plan_is_a_line_for_each_change() {
        let record = |value: &str| dns::Record {
            name: "example.org".into(),
            kind: dns::Kind::A,
            value: value.into(),
        };
        let mut lines = plan(
            "cloudflare",
            &[
                dns::Change::Create(record("192.0.2.1")),
                dns::Change::Update(dns::Update {
                    from: record("192.0.2.2"),
                    to: record("192.0.2.3"),
                }),
            ],
        );
        lines.push(pending(&Pending {
            name: "www.example.org".into(),
            host: Name::from_static("edge"),
            vendor: Name::from_static("cloudflare"),
        }));
        lines.extend(plan::<machine::Change>("google-cloud", &[]));
        let forge = |zone: &str| machine::Machine {
            host: "forge".into(),
            platform: machine::Platform::Aarch64Linux,
            settings: format!(
                r#"{{ zone = "{zone}", snapshots = {{ every = "1d", keep = "14d" }} }}"#
            ),
            image: "aarch64-linux.raw.zst".into(),
            credential: Vec::new(),
            addresses: Vec::new(),
            ports: machine::Ports {
                tcp: vec![22],
                udp: Vec::new(),
            },
        };
        lines.extend(plan(
            "google-cloud",
            &[machine::Change::Replace(machine::Update {
                from: forge("us-central1-a"),
                to: forge("us-central1-b"),
            })],
        ));
        lines.push(outcome(
            "cloudflare",
            &dns::Outcome::Made(record("192.0.2.1")),
        ));
        lines.push(outcome(
            "cloudflare",
            &dns::Outcome::Failed("answered 403".into()),
        ));
        let derivation = Derivation {
            path: "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system.drv".into(),
            platform: machine::Platform::X8664Linux,
        };
        lines.extend(builds(&[("system of exeter".into(), derivation)]));
        check(
            &lines,
            expect![[r#"
                + cloudflare: example.org A 192.0.2.1
                ~ cloudflare: example.org A 192.0.2.2 -> example.org A 192.0.2.3
                + cloudflare: www.example.org -> edge, once it is made
                ± google-cloud: forge aarch64-linux { zone = "us-central1-a", snapshots = { every = "1d", keep = "14d" } } tcp 22 -> forge aarch64-linux { zone = "us-central1-b", snapshots = { every = "1d", keep = "14d" } } tcp 22
                ✓ cloudflare: made example.org A 192.0.2.1
                ✗ cloudflare: failed: answered 403
                + build system of exeter: /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system.drv on x86_64-linux
            "#]],
        );
    }

    // A host that answers shows its version, serial and components beside its switch, and each
    // component that does not run below it; one that does not answer is silent.
    #[test]
    fn status_shows_each_host_beside_its_switch() {
        let mut declaration = declaration();
        declaration.hosts.insert(
            Name::from_static("rome"),
            Host {
                id: iroh_base::SecretKey::from_bytes(&[2; 32])
                    .public()
                    .to_string()
                    .parse()
                    .expect("an endpoint id is a host's id"),
                ..host()
            },
        );
        let status = Status {
            host: Name::from_static("exeter"),
            version: "1.0.0".into(),
            serial: Some(1),
            components: BTreeMap::from([
                (Name::from_static("log"), State::Running),
                (
                    Name::from_static("site"),
                    State::Restarting("trapped".into()),
                ),
            ]),
        };
        let system = StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system".into());
        let switch = Switch {
            host: Name::from_static("exeter"),
            system: system.clone(),
            stage: Stage::Done(Ok(())),
        };
        let exeter = declaration.hosts.get_mut("exeter").expect("exeter");
        exeter.system = Some(system);
        let statuses = BTreeMap::from([(Name::from_static("exeter"), status)]);
        let switches = BTreeMap::from([(Name::from_static("exeter"), switch)]);
        check(
            &super::status(&declaration, &statuses, &switches, false),
            expect![[r#"
                ✗ exeter: 1.0.0, serial 1, 1 of 2 components running, system /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system
                ✗ exeter: `site` is restarting: trapped
                ○ rome: silent
            "#]],
        );
        check(
            &super::status(&declaration, &statuses, &switches, true),
            expect![[r#"
                ✗ exeter: 1.0.0, serial 1, 1 of 2 components running, system /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system
                ✗ exeter: `site` is restarting: trapped
                = exeter: system /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system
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
