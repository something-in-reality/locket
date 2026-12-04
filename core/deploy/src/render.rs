//! What the commands print, and how it fits where it is shown.
//!
//! A [`Line`] is a coloured [`Mark`], a [`Name`] and its [`Detail`]s; a [`Table`] aligns lines in
//! columns at a [`Layout`]'s width; a [`Section`] is lines under headings in one table; a
//! [`Count`] states totals in words; [`Row`]s are `status`'s table. On a terminal a name or a
//! value wider than its column is cut with `…`, details wrap at the terminal's width, and a time
//! prints relative to now; elsewhere every value prints in full and a time in RFC 3339. A
//! [`Live`] region redraws work in progress. A failure prints on standard error after `error:`,
//! its [`Help`] after `help:`, as rustc prints them. `anstream` writes the styles, and strips them
//! where the stream is no terminal or `NO_COLOR` is set.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Write as _};
use std::io;
use std::time::Duration;

use anstyle::{AnsiColor, Style};
use control::{Counts, Stage};
use jiff::fmt::friendly::{Designator, Spacing, SpanPrinter};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, Unit, ZonedDateTimeDifference};

mod live;

pub(crate) use live::{Bar, Block, Live};

/// The columns before a name: two spaces, the mark and a space.
const MARGIN: usize = 4;

/// The columns between a name and its detail.
const GAP: usize = 2;

/// The fewest columns a detail wraps at.
const DETAIL: usize = 16;

/// The columns of a stage's segment in a [`bar`].
const SEGMENT: usize = 4;

/// The style of the label `error:`, clap's for its errors.
pub const ERROR: Style = AnsiColor::Red.on_default().bold();

/// What a line says of its subject, one symbol in its colour. A [`Count`] lists marks in this
/// order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mark {
    /// `+`, green: created.
    New,
    /// `~`, yellow: changed.
    Change,
    /// `±`, yellow: removed and made again.
    Replace,
    /// `-`, red: removed or archived.
    Remove,
    /// `=`, dimmed: unchanged.
    Unchanged,
    /// `✗`, red: failed.
    Failed,
    /// `✓`, green: done, or running the declared system.
    Done,
    /// `·`, dimmed: left as it is.
    Left,
    /// `…`, dimmed: in progress.
    Working,
    /// `◐`, yellow: a host changing to the declared system.
    Changing,
    /// `○`, dimmed: a host that never reported.
    Absent,
}

impl Mark {
    fn glyph(self) -> (char, Style) {
        let (green, yellow, red) = (AnsiColor::Green, AnsiColor::Yellow, AnsiColor::Red);
        match self {
            Mark::New => ('+', green.on_default()),
            Mark::Change => ('~', yellow.on_default()),
            Mark::Replace => ('±', yellow.on_default()),
            Mark::Remove => ('-', red.on_default()),
            Mark::Unchanged => ('=', Style::new().dimmed()),
            Mark::Failed => ('✗', red.on_default()),
            Mark::Done => ('✓', green.on_default()),
            Mark::Left => ('·', Style::new().dimmed()),
            Mark::Working => ('…', Style::new().dimmed()),
            Mark::Changing => ('◐', yellow.on_default()),
            Mark::Absent => ('○', Style::new().dimmed()),
        }
    }

    /// Returns what the mark says of a subject in a [`Count`], the verb agreeing with a `plural`
    /// subject.
    fn word(self, plural: bool) -> &'static str {
        match self {
            Mark::New => "new",
            Mark::Change if plural => "change",
            Mark::Change => "changes",
            Mark::Replace => "replaced",
            Mark::Remove => "removed",
            Mark::Unchanged => "unchanged",
            Mark::Failed => "failed",
            Mark::Done => "done",
            Mark::Left => "left",
            Mark::Working | Mark::Changing => "in progress",
            Mark::Absent => "absent",
        }
    }
}

impl Display for Mark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (symbol, style) = self.glyph();
        write!(f, "{style}{symbol}{style:#}")
    }
}

/// How many lines bear each mark.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Count(BTreeMap<Mark, usize>);

impl Count {
    /// Returns how many lines bear `mark`.
    pub fn of(&self, mark: Mark) -> usize {
        self.0.get(&mark).copied().unwrap_or_default()
    }

    /// Returns the count of each mark in words of `noun`, in the mark's colour: `1 host new`,
    /// `2 hosts change`.
    pub fn words<'a>(&'a self, noun: &'a str) -> impl Iterator<Item = String> + 'a {
        self.0.iter().filter_map(move |(mark, &count)| {
            let words = counted(count, noun, &format!(" {}", mark.word(count != 1)))?;
            let style = mark.glyph().1;
            Some(format!("{style}{words}{style:#}"))
        })
    }
}

impl FromIterator<Mark> for Count {
    fn from_iter<I: IntoIterator<Item = Mark>>(marks: I) -> Count {
        let mut count = Count(BTreeMap::new());
        count.extend(marks);
        count
    }
}

impl Extend<Mark> for Count {
    fn extend<I: IntoIterator<Item = Mark>>(&mut self, marks: I) {
        for mark in marks {
            *self.0.entry(mark).or_default() += 1;
        }
    }
}

/// Returns `<count> <noun><state>`, the noun agreeing in number, or `None` when `count` is zero.
fn counted(count: usize, noun: &str, state: &str) -> Option<String> {
    let plural = if count == 1 { "" } else { "s" };
    (count > 0).then(|| format!("{count} {noun}{plural}{state}"))
}

/// A heading, written bold.
#[derive(Debug, Clone, Copy)]
pub struct Heading<T>(pub T);

impl<T: Display> Display for Heading<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let style = Style::new().bold();
        write!(f, "{style}{}{style:#}", self.0)
    }
}

/// A line's subject: a kind, written dimmed, and the subject's own name, as `dns record` and
/// `TXT example.org`, or a host's name alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Name {
    kind: String,
    subject: String,
}

impl Name {
    /// Returns the name of `subject`, of the kind `kind`.
    pub fn new(kind: impl Into<String>, subject: impl Into<String>) -> Name {
        Name {
            kind: kind.into(),
            subject: subject.into(),
        }
    }

    /// Returns the kind and the subject, joined by a space.
    pub fn plain(&self) -> String {
        match (self.kind.is_empty(), self.subject.is_empty()) {
            (true, _) => self.subject.clone(),
            (false, true) => self.kind.clone(),
            (false, false) => format!("{} {}", self.kind, self.subject),
        }
    }

    /// Returns the name cut in its middle to `width`, when one is given, with its kind dimmed,
    /// and the columns it takes.
    fn styled(&self, width: Option<usize>) -> (String, usize) {
        let plain = self.plain();
        let (shown, start) = match width {
            Some(width) => middle(&plain, width),
            None => (plain.clone(), columns(&plain)),
        };
        let (kind, rest) = shown.split_at(char_index(&shown, columns(&self.kind).min(start)));
        let style = Style::new().dimmed();
        (format!("{style}{kind}{style:#}{rest}"), columns(&shown))
    }
}

impl From<&str> for Name {
    fn from(subject: &str) -> Name {
        Name::new("", subject)
    }
}

/// What a line says after its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detail {
    /// Text, its words wrapped at the width; each of its lines starts a line.
    Text(String),
    /// Items joined by ` · `, wrapped between items, each cut at its end to the width.
    Items(Vec<String>),
    /// `field value` joined by ` · `, wrapped between fields.
    Fields(Vec<(String, String)>),
    /// `field  held → declared`, one per line; the field column is left out when every field is
    /// empty.
    Changes(Vec<(String, String, String)>),
}

impl Detail {
    /// Returns the text `text`.
    pub fn text(text: impl Into<String>) -> Detail {
        Detail::Text(text.into())
    }

    /// Returns the detail's lines, each at most `width` columns when one is given.
    fn lines(&self, width: Option<usize>) -> Vec<String> {
        match self {
            Detail::Text(text) => text
                .lines()
                .flat_map(|line| {
                    pack(
                        line.split(' ').map(|word| atom(cut(word, width))),
                        " ",
                        width,
                    )
                })
                .collect(),
            Detail::Items(items) => pack(
                items.iter().map(|item| atom(cut(item, width))),
                " · ",
                width,
            ),
            Detail::Fields(fields) => {
                let fields = fields.iter().map(|(field, value)| {
                    let room = width.map(|width| width.saturating_sub(columns(field) + 1));
                    atom(format!("{field} {}", cut(value, room)))
                });
                pack(fields, " · ", width)
            }
            Detail::Changes(changes) => {
                let column = changes.iter().map(|(field, ..)| columns(field)).max();
                let dim = Style::new().dimmed();
                changes
                    .iter()
                    .map(|(field, held, declared)| {
                        let lead = match column.unwrap_or_default() {
                            0 => String::new(),
                            column => format!("{field:column$}{:GAP$}", ""),
                        };
                        let (held, declared) = match width {
                            Some(width) => {
                                let room = width.saturating_sub(columns(&lead) + 3);
                                let (one, two) = share(columns(held), columns(declared), room);
                                (end(held, one), end(declared, two))
                            }
                            None => (held.clone(), declared.clone()),
                        };
                        format!("{lead}{dim}{held} →{dim:#} {declared}")
                    })
                    .collect()
            }
        }
    }
}

/// One line of output: its mark, its name, and its details, each starting a line under the
/// detail column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// What the line says of its subject.
    pub mark: Mark,
    /// The subject.
    pub name: Name,
    details: Vec<Detail>,
}

impl Line {
    /// Returns the line of `name` with `mark`, and no detail.
    pub fn new(mark: Mark, name: Name) -> Line {
        Line {
            mark,
            name,
            details: Vec::new(),
        }
    }

    /// Returns the line with `detail` after its details.
    #[must_use]
    pub fn with(mut self, detail: Detail) -> Line {
        self.details.push(detail);
        self
    }

    /// Returns the line's details on one line, unstyled, joined by ` · `.
    pub fn summary(&self) -> String {
        let lines = self.details.iter().flat_map(|detail| detail.lines(None));
        let lines: Vec<String> = lines.map(|line| plain(&line)).collect();
        lines.join(" · ")
    }
}

/// Where a terminal shows output: its width, and the time now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terminal {
    /// The terminal's columns.
    pub width: usize,
    /// The time relative times are read against.
    pub now: Timestamp,
}

/// Where output is shown: a [`Terminal`], or a stream of unlimited width, as a pipe or a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Layout(pub Option<Terminal>);

impl Layout {
    /// Returns the layout of standard output.
    pub fn stdout() -> Layout {
        let size = terminal_size::terminal_size_of(io::stdout());
        Layout(size.map(|(terminal_size::Width(width), _)| Terminal {
            width: usize::from(width),
            now: Timestamp::now(),
        }))
    }

    /// Returns `time` relative to now on a terminal, as `12 minutes ago`, and in RFC 3339 to
    /// the second elsewhere.
    pub fn time(&self, time: Timestamp) -> String {
        match self.0 {
            Some(Terminal { now, .. }) => ago(time, now),
            None => format!("{time:.0}"),
        }
    }

    /// Returns the table of lines named `names`: the name column as wide as the longest name,
    /// on a terminal the longest that fits half its width.
    pub fn table<'a>(&self, names: impl IntoIterator<Item = &'a Name>) -> Table {
        let width = self.0.map(|terminal| terminal.width);
        let half = width.map(|width| width.saturating_sub(MARGIN + GAP) / 2);
        let names = names.into_iter().map(|name| columns(&name.plain()));
        let name = names
            .filter(|name| half.is_none_or(|half| *name <= half))
            .max()
            .unwrap_or_default();
        Table { name, width }
    }
}

/// The columns of a group of lines: the name column's width, and the terminal's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    name: usize,
    width: Option<usize>,
}

impl Table {
    /// Returns `line` as `  <mark> <name>  <detail>`, each further line of its details indented
    /// to the detail column. A name wider than its column is cut in its middle to the terminal's
    /// width, and its details start on the next line; a line with an empty name starts its
    /// details at the name column.
    pub fn line(&self, line: &Line) -> String {
        let named = line.name != Name::default();
        let column = if named {
            MARGIN + self.name + GAP
        } else {
            MARGIN
        };
        let room = self
            .width
            .map(|width| width.saturating_sub(column).max(DETAIL));
        let (name, shown) = self.name(&line.name);
        let mut text = format!("  {} {name}", line.mark);
        let details = line.details.iter().flat_map(|detail| detail.lines(room));
        for (index, detail) in details.enumerate() {
            let padding = match index {
                0 if !named => 0,
                0 if shown <= self.name => self.name - shown + GAP,
                _ => {
                    text.push('\n');
                    column
                }
            };
            write!(text, "{:padding$}{detail}", "").expect("a string takes every write");
        }
        text
    }

    /// Returns `name` padded to the detail column, as a line starts it after its mark.
    fn padded(&self, name: &Name) -> String {
        let (styled, shown) = self.name(name);
        let padding = self.name.saturating_sub(shown) + GAP;
        format!("{styled}{:padding$}", "")
    }

    fn name(&self, name: &Name) -> (String, usize) {
        name.styled(self.width.map(|width| width.saturating_sub(MARGIN)))
    }
}

/// A section of a plan: groups of lines, each under its heading, in one table.
#[derive(Debug, Default)]
pub(crate) struct Section(pub(crate) Vec<(String, Vec<Line>)>);

impl Section {
    /// Returns the table of the section's lines.
    pub(crate) fn table(&self, layout: &Layout) -> Table {
        layout.table(
            self.0
                .iter()
                .flat_map(|(_, lines)| lines)
                .map(|line| &line.name),
        )
    }

    /// Returns each heading and its lines, a blank line between the groups.
    pub(crate) fn render(&self, layout: &Layout) -> String {
        let table = self.table(layout);
        let groups: Vec<String> = (self.0.iter())
            .map(|(heading, lines)| {
                let lines: String = lines.iter().map(|line| table.line(line) + "\n").collect();
                format!("{heading}\n{lines}")
            })
            .collect();
        groups.join("\n")
    }
}

/// Returns `sections`, each a plan with its count and the noun it counts, a blank line between
/// them, then their totals in words wrapped between totals; `no changes` when no line creates,
/// changes, replaces or removes.
pub(crate) fn plans(sections: &[(&Section, &Count, &str)], layout: &Layout) -> String {
    let rendered: Vec<String> = (sections.iter())
        .map(|(section, _, _)| section.render(layout))
        .filter(|section| !section.is_empty())
        .collect();
    let changing = [Mark::New, Mark::Change, Mark::Replace, Mark::Remove];
    let changes =
        (sections.iter()).any(|(_, count, _)| changing.iter().any(|mark| count.of(*mark) > 0));
    let totals = (sections.iter()).flat_map(|(_, count, noun)| count.words(noun));
    let width = layout.0.map(|terminal| terminal.width.saturating_sub(2));
    let totals: Vec<String> = pack(totals.map(atom), " · ", width)
        .iter()
        .map(|line| format!("  {line}"))
        .collect();
    let totals = match changes {
        false => String::from("  no changes"),
        true => totals.join("\n"),
    };
    format!("{}\n{totals}\n", rendered.join("\n"))
}

/// What a `deploy` did, as its last line says: the sections that failed, how each host it waited
/// for ended, a host whose machine it skipped as left, and each change to the accounts.
#[derive(Debug, Default)]
pub(crate) struct Summary {
    pub(crate) failed: BTreeSet<&'static str>,
    pub(crate) hosts: Count,
    pub(crate) changes: Count,
}

impl Display for Summary {
    /// Writes `<mark> <counts>`: failed when a section, a host or a change failed, in progress
    /// when a host is pending or skipped, and done otherwise; then each section that failed and
    /// each count that is not zero, or `no changes`; as `✓ 2 hosts running · 5 changes`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (hosts, changes) = (&self.hosts, &self.changes);
        let failures = hosts.of(Mark::Failed) + changes.of(Mark::Failed);
        let mark = if !self.failed.is_empty() || failures > 0 {
            Mark::Failed
        } else if hosts.of(Mark::Working) + hosts.of(Mark::Left) > 0 {
            Mark::Working
        } else {
            Mark::Done
        };
        let counts = [
            counted(hosts.of(Mark::Failed), "host", " failed"),
            counted(changes.of(Mark::Failed), "change", " failed"),
            counted(hosts.of(Mark::Done), "host", " running"),
            counted(hosts.of(Mark::Working), "host", " pending"),
            counted(hosts.of(Mark::Left), "host", " skipped"),
            counted(changes.of(Mark::Done), "change", ""),
            counted(changes.of(Mark::Left), "change", " left"),
        ];
        let failed = self
            .failed
            .iter()
            .map(|section| format!("{section} failed"));
        let parts: Vec<String> = failed.chain(counts.into_iter().flatten()).collect();
        match parts.is_empty() {
            true => write!(f, "{mark} no changes"),
            false => write!(f, "{mark} {}", parts.join(" · ")),
        }
    }
}

/// A row of `status`'s table: `>` on this machine, its mark, its cells, its state, and the
/// lines beneath it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) here: bool,
    pub(crate) mark: Mark,
    pub(crate) cells: [String; 3],
    pub(crate) state: String,
    pub(crate) beneath: Vec<String>,
}

/// Returns `rows` as lines: each cell padded to the widest of its column and three spaces, a
/// column no row fills left out, then the state; each line beneath a row indented past its
/// mark.
pub(crate) fn rows(rows: &[Row]) -> Vec<String> {
    let widths: [usize; 3] = std::array::from_fn(|cell| {
        rows.iter()
            .map(|row| columns(&row.cells[cell]))
            .max()
            .unwrap_or_default()
    });
    let mut lines = Vec::new();
    for row in rows {
        let margin = if row.here { '>' } else { ' ' };
        let mut line = format!("{margin} {} ", row.mark);
        for (cell, &width) in row
            .cells
            .iter()
            .zip(&widths)
            .filter(|(_, width)| **width > 0)
        {
            write!(line, "{cell:width$}   ").expect("a string takes every write");
        }
        line.push_str(&row.state);
        lines.push(line);
        lines.extend(row.beneath.iter().map(|beneath| format!("    {beneath}")));
    }
    lines
}

/// Returns the bar of four segments, one per [`Stage`]: those before `stage` full and green,
/// `stage`'s filled to `fraction`, none when it is unknown, in yellow or in red when it `failed`,
/// and those after it empty and dimmed.
pub(crate) fn bar(stage: Stage, fraction: Option<f32>, failed: bool) -> String {
    let current = if failed {
        AnsiColor::Red
    } else {
        AnsiColor::Yellow
    };
    let segments = Stage::ALL.map(|each| {
        let (style, filled) = match each.cmp(&stage) {
            std::cmp::Ordering::Less => (AnsiColor::Green.on_default(), SEGMENT),
            std::cmp::Ordering::Equal => {
                let done = fraction.map_or(0.0, |fraction| fraction.clamp(0.0, 1.0));
                (
                    current.on_default(),
                    (done * SEGMENT as f32).round() as usize,
                )
            }
            std::cmp::Ordering::Greater => (Style::new().dimmed(), 0),
        };
        let (full, empty) = ("━".repeat(filled), "─".repeat(SEGMENT - filled));
        format!("{style}{full}{empty}{style:#}")
    });
    segments.join(" ")
}

/// Returns a host changing: the [`bar`] at `stage` filled to the fraction of `counts`, the
/// stage's word, and `counts` when they are known.
pub(crate) fn changing(stage: Stage, counts: Option<Counts>) -> String {
    let fraction = counts.as_ref().and_then(Counts::fraction);
    let word = counts.map_or_else(
        || stage.to_string(),
        |counts| format!("{stage}  {}", amount(stage, counts)),
    );
    format!("{}  {word}", bar(stage, fraction, false))
}

/// Returns `counts` of `stage`: a fetch's as [`bytes`], and any other stage's as numbers,
/// `14 / 112`.
fn amount(stage: Stage, Counts { done, total }: Counts) -> String {
    match stage {
        Stage::Fetch => bytes(done, total),
        _ => format!("{done} / {total}"),
    }
}

/// Returns `done` bytes of `total` in the binary unit of the total with one decimal,
/// `1.2 / 2.9 GiB`.
pub(crate) fn bytes(done: u64, total: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let power = (0..UNITS.len() - 1)
        .take_while(|power| total >> (10 * (power + 1)) > 0)
        .count();
    let scale = (1_u64 << (10 * power)) as f64;
    let scaled = |bytes: u64| bytes as f64 / scale;
    format!(
        "{:.1} / {:.1} {}",
        scaled(done),
        scaled(total),
        UNITS[power]
    )
}

/// How many of a console's newest lines [`console`] shows.
pub(crate) const CONSOLE: usize = 20;

/// Returns the newest [`CONSOLE`] lines of `host`'s console `text` under a heading, each
/// indented and without its styles and carriage returns, and the blank lines at its end left
/// out.
pub(crate) fn console(host: &identity::Name, text: &str) -> String {
    let text = plain(text).replace('\r', "");
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(0, |last| last + 1);
    let shown = &lines[end.saturating_sub(CONSOLE)..end];
    let mut rendered = format!("{}\n", Heading(format!("console of `{host}`")));
    if shown.is_empty() {
        rendered += "  (empty)\n";
    }
    for line in shown {
        rendered += &format!("  {line}\n");
    }
    rendered
}

/// Returns `duration` in jiff's friendly format, as `30s` or `10m`.
pub fn duration(duration: Duration) -> String {
    SpanPrinter::new().unsigned_duration_to_string(&duration)
}

/// Returns how long before `now` `time` is, in its largest whole unit.
fn elapsed(time: Timestamp, now: Timestamp) -> Span {
    let (then, now) = (
        time.to_zoned_datetime(TimeZone::UTC),
        now.to_zoned_datetime(TimeZone::UTC),
    );
    let units = [
        Unit::Year,
        Unit::Month,
        Unit::Week,
        Unit::Day,
        Unit::Hour,
        Unit::Minute,
        Unit::Second,
    ];
    units
        .into_iter()
        .filter_map(|unit| {
            let difference = ZonedDateTimeDifference::new(&now)
                .largest(unit)
                .smallest(unit);
            then.since(difference).ok()
        })
        .find(|span| !span.is_zero())
        .unwrap_or_else(Span::new)
}

/// Returns how long before `now` `time` is, in its largest whole unit: `12 minutes ago`.
fn ago(time: Timestamp, now: Timestamp) -> String {
    SpanPrinter::new()
        .designator(Designator::Verbose)
        .spacing(Spacing::BetweenUnitsAndDesignators)
        .span_to_string(&elapsed(time, now))
}

/// Returns how long before `now` `time` is, in its largest whole unit, compactly: `4m`.
pub(crate) fn age(time: Timestamp, now: Timestamp) -> String {
    SpanPrinter::new()
        .designator(Designator::Compact)
        .span_to_string(&elapsed(time, now).negate())
}

/// Returns `text` without its styles.
pub(crate) fn plain(text: &str) -> String {
    anstream::adapter::strip_str(text).to_string()
}

/// Returns the columns `text` takes: one per character.
fn columns(text: &str) -> usize {
    text.chars().count()
}

/// Returns the byte index of `text`'s character at `index`.
fn char_index(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

/// Returns `text` cut at its end to `width` columns, when one is given.
fn cut(text: &str, width: Option<usize>) -> String {
    width.map_or_else(|| text.to_owned(), |width| end(text, width))
}

/// Returns `text` cut at its end to `width` columns, `…` its last.
fn end(text: &str, width: usize) -> String {
    if columns(text) <= width {
        return text.to_owned();
    }
    let kept = &text[..char_index(text, width.saturating_sub(1))];
    format!("{kept}…")
}

/// Returns `text` cut in its middle to `width` columns, `…` between its start and its end, with
/// how many characters of its start it keeps.
fn middle(text: &str, width: usize) -> (String, usize) {
    let length = columns(text);
    if length <= width {
        return (text.to_owned(), length);
    }
    let kept = width.saturating_sub(1);
    let (start, finish) = (kept.div_ceil(2), kept / 2);
    let head = &text[..char_index(text, start)];
    let tail = &text[char_index(text, length - finish)..];
    (format!("{head}…{tail}"), start)
}

/// Returns the widths two values of `one` and `two` columns are cut to, to fit `room` together:
/// each in full when both fit; else the shorter in full when it fits half the room, and the
/// longer the rest.
fn share(one: usize, two: usize, room: usize) -> (usize, usize) {
    let half = room / 2;
    match (one, two) {
        _ if one + two <= room => (one, two),
        _ if one <= half => (one, room - one),
        _ if two <= half => (room - two, two),
        _ => (half, room - half),
    }
}

/// Returns `text` with the columns it takes unstyled.
fn atom(text: String) -> (usize, String) {
    (columns(&plain(&text)), text)
}

/// Returns `atoms` joined by `separator` into lines of at most `width` columns, broken between
/// atoms; one line when no width is given.
fn pack(
    atoms: impl IntoIterator<Item = (usize, String)>,
    separator: &str,
    width: Option<usize>,
) -> Vec<String> {
    let gap = columns(separator);
    let mut lines: Vec<(usize, String)> = Vec::new();
    for (size, atom) in atoms {
        match lines.last_mut() {
            Some((used, line)) if width.is_none_or(|width| *used + gap + size <= width) => {
                *used += gap + size;
                line.push_str(separator);
                line.push_str(&atom);
            }
            _ => lines.push((size, atom)),
        }
    }
    lines.into_iter().map(|(_, line)| line).collect()
}

/// A failure with what its reader can do, printed after it on its own `help:` line, and its
/// cause.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Help {
    message: String,
    help: String,
    #[source]
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl Help {
    /// Returns the failure `message` with `help`.
    pub fn new(message: impl Into<String>, help: impl Into<String>) -> Help {
        Help {
            message: message.into(),
            help: help.into(),
            source: None,
        }
    }

    /// Returns the failure caused by `source`.
    #[must_use]
    pub fn caused_by(
        mut self,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Help {
        self.source = Some(source.into());
        self
    }
}

/// Returns the help of the first error in `error`'s chain that carries one.
fn help(error: &anyhow::Error) -> Option<Cow<'_, str>> {
    error.chain().find_map(|cause| {
        let declared = cause.downcast_ref::<declaration::Error>();
        let built = cause.downcast_ref::<build::Error>();
        let controlled = cause.downcast_ref::<control::Error>();
        let refused = cause.downcast_ref::<crate::Refusal>();
        (cause
            .downcast_ref::<Help>()
            .map(|help| Cow::Borrowed(help.help.as_str())))
        .or_else(|| declared.and_then(declaration::Error::help).map(Cow::Owned))
        .or_else(|| built.and_then(build::Error::help).map(Cow::Owned))
        .or_else(|| controlled.and_then(control::Error::help).map(Cow::Owned))
        .or_else(|| refused.and_then(crate::Refusal::help).map(Cow::Owned))
    })
}

/// Prints `error` on standard error after `error:` and `subject`, its causes, then its help.
pub fn failed(subject: &str, error: &anyhow::Error) {
    anstream::eprintln!("{ERROR}error:{ERROR:#} {subject}{error:?}");
    if let Some(help) = help(error) {
        advise(&help);
    }
}

/// Returns `error` as [`failed`] prints it, without styles.
#[must_use]
pub fn rendered(error: &anyhow::Error) -> String {
    match help(error) {
        Some(help) => format!("{error:?}\nhelp: {help}"),
        None => format!("{error:?}"),
    }
}

/// Prints `help` on standard error after `help:`.
pub fn advise(help: &str) {
    let style = Style::new().bold();
    anstream::eprintln!("{style}help:{style:#} {help}");
}

/// Standard output's reader left, as `locket logs | head` does: the commands that print records
/// stop, and the process exits 0.
#[derive(Debug, thiserror::Error)]
#[error("standard output closed")]
pub struct Closed;

/// Returns `error`, a failed write to standard output, as [`Closed`] when its reader left.
#[must_use]
pub fn output(error: io::Error) -> anyhow::Error {
    if error.kind() == io::ErrorKind::BrokenPipe {
        Closed.into()
    } else {
        anyhow::Error::from(error).context("failed to write to standard output")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(width: usize) -> Layout {
        let now = "2026-12-01T01:46:29Z".parse().expect("a time");
        Layout(Some(Terminal { width, now }))
    }

    // A name is cut in its middle and a value at its end; a field list wraps between fields; a
    // change's held and declared values share what room is left.
    #[test]
    fn cuts_and_wraps_to_the_width() {
        assert_eq!(middle("abcdefghij", 5), (String::from("ab…ij"), 2));
        assert_eq!(end("abcdefghij", 5), "abcd…");
        assert_eq!(share(3, 30, 20), (3, 17));
        assert_eq!(share(30, 30, 20), (10, 10));
        let fields = Detail::Fields(vec![
            (String::from("proxied"), String::from("false")),
            (String::from("ttl"), String::from("3600")),
            (String::from("content"), "x".repeat(40)),
        ]);
        let table = terminal(60).table([&Name::new("dns record", "TXT a.org")]);
        let line = Line::new(Mark::New, Name::new("dns record", "TXT a.org")).with(fields);
        assert_eq!(
            plain(&table.line(&line)),
            format!(
                "  + dns record TXT a.org  proxied false · ttl 3600\n{:26}content {}…",
                "",
                "x".repeat(25)
            )
        );
    }

    // On a terminal a time prints in its largest whole unit before now, elsewhere in RFC 3339;
    // an age is in the largest whole unit of seconds, minutes, hours and days.
    #[test]
    fn times_print_relative_on_a_terminal() {
        let time: Timestamp = "2026-12-01T01:34:29Z".parse().expect("a time");
        assert_eq!(terminal(80).time(time), "12 minutes ago");
        assert_eq!(Layout::default().time(time), "2026-12-01T01:34:29Z");
        let old: Timestamp = "2026-11-18T09:02:00Z".parse().expect("a time");
        assert_eq!(terminal(80).time(old), "1 week ago");
        let now: Timestamp = "2026-12-02T12:00:00Z".parse().expect("a time");
        for (time, expected) in [
            ("2026-12-02T11:59:30Z", "30s"),
            ("2026-12-02T11:56:00Z", "4m"),
            ("2026-12-02T10:00:00Z", "2h"),
            ("2026-11-29T12:00:00Z", "3d"),
        ] {
            assert_eq!(age(time.parse().expect("a time"), now), expected, "{time}");
        }
    }

    // A count states each mark's total in words, its verb agreeing with its noun; totals wrap
    // between totals at the width, and a plan that creates, changes, replaces and removes
    // nothing is `no changes`.
    #[test]
    fn totals_are_words() {
        let count: Count = [Mark::Unchanged, Mark::Change, Mark::Unchanged]
            .into_iter()
            .collect();
        let words: Vec<String> = count.words("host").map(|word| plain(&word)).collect();
        assert_eq!(words, ["1 host changes", "2 hosts unchanged"]);
        let section = Section::default();
        let sections = [(&section, &count, "host"), (&section, &count, "resource")];
        let planned = plans(&sections, &terminal(48));
        assert_eq!(
            plain(&planned),
            "\n  1 host changes · 2 hosts unchanged\n  1 resource changes · 2 resources unchanged\n"
        );
        let none = plans(&[], &Layout::default());
        assert_eq!(none, "\n  no changes\n");
        let unchanged: Count = [Mark::Unchanged, Mark::Unchanged].into_iter().collect();
        let unchanged = plans(&[(&section, &unchanged, "host")], &Layout::default());
        assert_eq!(unchanged, "\n  no changes\n");
    }

    // The state column starts at one position on every row, after the roles column, which a row
    // without roles leaves empty; the columns are three spaces apart and no line ends in a space.
    // A bar has a segment for each stage: those before the current one full, the current one
    // filled to its fraction, none when it is unknown, and those after it empty.
    #[test]
    fn rows_align_their_columns() {
        let row = |here, mark, cells: [&str; 3], state: String| Row {
            here,
            mark,
            cells: cells.map(str::to_owned),
            state,
            beneath: Vec::new(),
        };
        let rows = [
            row(
                false,
                Mark::Done,
                ["laptop", "macOS", "store, builder"],
                "2h".into(),
            ),
            row(true, Mark::Done, ["dev", "laptop", "builder"], "4m".into()),
            row(
                false,
                Mark::Changing,
                ["mail", "GCP", ""],
                changing(Stage::Switch, None),
            ),
            row(
                false,
                Mark::Failed,
                ["web", "GCP", ""],
                format!("{}  error: no space", bar(Stage::Confirm, None, true)),
            ),
            row(
                false,
                Mark::Absent,
                ["new", "GCP", ""],
                "not created".into(),
            ),
        ];
        let table: Vec<String> = super::rows(&rows).iter().map(|line| plain(line)).collect();
        expect_test::expect![[r#"
              ✓ laptop   macOS    store, builder   2h
            > ✓ dev      laptop   builder          4m
              ◐ mail     GCP                       ━━━━ ━━━━ ──── ────  switch
              ✗ web      GCP                       ━━━━ ━━━━ ━━━━ ────  error: no space
              ○ new      GCP                       not created"#]]
        .assert_eq(&table.join("\n"));
        let bars = [
            (Stage::Build, None),
            (Stage::Fetch, None),
            (Stage::Fetch, Some(0.5)),
            (Stage::Switch, Some(1.0)),
            (Stage::Confirm, Some(2.0)),
        ];
        let bars = bars.map(|(stage, fraction)| plain(&bar(stage, fraction, false)));
        let counts = [
            changing(
                Stage::Build,
                Some(Counts {
                    done: 14,
                    total: 112,
                }),
            ),
            changing(Stage::Fetch, Some(Counts { done: 0, total: 0 })),
        ];
        expect_test::expect![[r#"
            ──── ──── ──── ────
            ━━━━ ──── ──── ────
            ━━━━ ━━── ──── ────
            ━━━━ ━━━━ ━━━━ ────
            ━━━━ ━━━━ ━━━━ ━━━━
            ━─── ──── ──── ────  build  14 / 112
            ━━━━ ──── ──── ────  fetch  0.0 / 0.0 B"#]]
        .assert_eq(&[bars.join("\n"), plain(&counts.join("\n"))].join("\n"));
    }

    // A console shows its newest lines, plain, without carriage returns or the blank lines at its
    // end; an empty one says so.
    #[test]
    fn a_console_shows_its_newest_lines() {
        let host: identity::Name = "forge".parse().expect("a name");
        let mut text: String = (1..=25).map(|n| format!("line {n}\r\n")).collect();
        text += "\x1b[0;32m  OK  \x1b[0m] Started locket.service.\r\n\r\n\n";
        let rendered = [plain(&console(&host, &text)), plain(&console(&host, "\n"))];
        expect_test::expect![[r#"
            console of `forge`
              line 7
              line 8
              line 9
              line 10
              line 11
              line 12
              line 13
              line 14
              line 15
              line 16
              line 17
              line 18
              line 19
              line 20
              line 21
              line 22
              line 23
              line 24
              line 25
                OK  ] Started locket.service.
            console of `forge`
              (empty)
        "#]]
        .assert_eq(&rendered.concat());
    }

    // A deploy's last line is failed while anything failed, in progress while a host is pending
    // or its machine skipped, and done otherwise, with each count that is not zero.
    #[test]
    fn a_summary_counts_hosts_and_changes() {
        let summary = |failed: &[&'static str], hosts: &[Mark], changes: &[Mark]| Summary {
            failed: failed.iter().copied().collect(),
            hosts: hosts.iter().copied().collect(),
            changes: changes.iter().copied().collect(),
        };
        let summaries = [
            summary(&[], &[], &[]),
            summary(&[], &[Mark::Done, Mark::Done], &[Mark::Done, Mark::Left]),
            summary(&[], &[Mark::Done, Mark::Working], &[]),
            summary(&[], &[Mark::Done, Mark::Left], &[]),
            summary(&["accounts"], &[Mark::Failed, Mark::Done], &[Mark::Failed]),
        ];
        let rendered: Vec<String> = summaries.iter().map(ToString::to_string).collect();
        expect_test::expect![[r#"
            ✓ no changes
            ✓ 2 hosts running · 1 change · 1 change left
            … 1 host running · 1 host pending
            … 1 host running · 1 host skipped
            ✗ accounts failed · 1 host failed · 1 change failed · 1 host running"#]]
        .assert_eq(&plain(&rendered.join("\n")));
    }

    #[test]
    fn only_a_closed_output_is_closed() {
        let closed = output(io::ErrorKind::BrokenPipe.into()).context("failed to print");
        assert!(closed.is::<Closed>());
        assert!(!output(io::ErrorKind::StorageFull.into()).is::<Closed>());
        let elsewhere = anyhow::Error::from(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(!elsewhere.is::<Closed>());
    }
}
