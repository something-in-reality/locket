//! How `diff`, `deploy`, `update` and `status` lay out what they print. A [`Line`] is a
//! coloured [`Mark`], a [`Name`] and its [`Detail`]s; a [`Table`] aligns lines in columns at a
//! [`Layout`]'s width; a [`Count`] states totals in words. On a terminal, a name or a value wider
//! than its column is cut with `…`, details wrap at the terminal's width, and a time prints
//! relative to now; elsewhere every value prints in full and a time in RFC 3339. `anstream`
//! writes the styles, and strips them where the stream is no terminal or `NO_COLOR` is set.

use std::collections::BTreeMap;
use std::fmt::{self, Display, Write as _};
use std::io;
use std::time::Duration;

use anstyle::{AnsiColor, Style};
use jiff::fmt::friendly::{Designator, Spacing, SpanPrinter};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, Unit, ZonedDateTimeDifference};

/// The columns before a name: two spaces, the mark and a space.
const MARGIN: usize = 4;

/// The columns between a name and its detail.
const GAP: usize = 2;

/// The fewest columns a detail wraps at.
const DETAIL: usize = 16;

/// What a line says of its subject, written as one symbol in its colour. A [`Count`] lists marks
/// in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Mark {
    /// `+`, green: created.
    New,
    /// `~`, yellow: changed.
    Change,
    /// `-`, red: removed or archived.
    Remove,
    /// `=`, dimmed: unchanged.
    Unchanged,
    /// `✗`, red: failed, followed by the reason.
    Failed,
    /// `✓`, green: done.
    Done,
    /// `·`, dimmed: left as it is, followed by why.
    Left,
    /// `…`, dimmed: in progress, followed by what it does.
    Working,
}

impl Mark {
    /// Returns the mark's symbol.
    fn symbol(self) -> char {
        match self {
            Mark::New => '+',
            Mark::Change => '~',
            Mark::Remove => '-',
            Mark::Unchanged => '=',
            Mark::Failed => '✗',
            Mark::Done => '✓',
            Mark::Left => '·',
            Mark::Working => '…',
        }
    }

    /// Returns the mark's style.
    fn style(self) -> Style {
        match self {
            Mark::New | Mark::Done => AnsiColor::Green.on_default(),
            Mark::Change => AnsiColor::Yellow.on_default(),
            Mark::Remove | Mark::Failed => AnsiColor::Red.on_default(),
            Mark::Unchanged | Mark::Left | Mark::Working => Style::new().dimmed(),
        }
    }
}

impl Mark {
    /// Returns what the mark says of a subject, the verb agreeing with a `plural` subject.
    fn word(self, plural: bool) -> &'static str {
        match self {
            Mark::New => "new",
            Mark::Change if plural => "change",
            Mark::Change => "changes",
            Mark::Remove => "removed",
            Mark::Unchanged => "unchanged",
            Mark::Failed => "failed",
            Mark::Done => "done",
            Mark::Left => "left",
            Mark::Working => "in progress",
        }
    }
}

impl Display for Mark {
    /// Writes the symbol in its colour.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let style = self.style();
        write!(f, "{style}{}{style:#}", self.symbol())
    }
}

/// How many lines bear each mark.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Count(BTreeMap<Mark, usize>);

impl Count {
    /// Returns how many lines bear `mark`.
    pub(crate) fn of(&self, mark: Mark) -> usize {
        self.0.get(&mark).copied().unwrap_or_default()
    }

    /// Returns the count of each mark in words of `noun`, in its mark's colour and in the order
    /// of marks: `1 host new`, `2 hosts change`, `46 resources unchanged`.
    pub(crate) fn words<'a>(&'a self, noun: &'a str) -> impl Iterator<Item = String> + 'a {
        self.0.iter().map(move |(mark, count)| {
            let plural = *count != 1;
            let noun = if plural {
                format!("{noun}s")
            } else {
                noun.to_owned()
            };
            let style = mark.style();
            format!("{style}{count} {noun} {}{style:#}", mark.word(plural))
        })
    }
}

impl FromIterator<Mark> for Count {
    fn from_iter<I: IntoIterator<Item = Mark>>(marks: I) -> Count {
        let mut count = BTreeMap::new();
        for mark in marks {
            *count.entry(mark).or_default() += 1;
        }
        Count(count)
    }
}

/// A heading, written bold.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Heading<T>(pub(crate) T);

impl<T: Display> Display for Heading<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let style = Style::new().bold();
        write!(f, "{style}{}{style:#}", self.0)
    }
}

/// A line's subject: a kind, written dimmed, and the subject's own name, as `dns record` and
/// `TXT example.org`, or a host's name alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Name {
    kind: String,
    subject: String,
}

impl Name {
    /// Returns the name of `subject`, of the kind `kind`.
    pub(crate) fn new(kind: impl Into<String>, subject: impl Into<String>) -> Name {
        Name {
            kind: kind.into(),
            subject: subject.into(),
        }
    }

    /// Returns the name without its style: the kind and the subject, joined by a space.
    pub(crate) fn plain(&self) -> String {
        [self.kind.as_str(), self.subject.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Returns whether the name is empty.
    fn is_empty(&self) -> bool {
        self.kind.is_empty() && self.subject.is_empty()
    }

    /// Returns the name cut in its middle to `width`, when one is given, with its kind dimmed,
    /// and the columns it takes.
    fn styled(&self, width: Option<usize>) -> (String, usize) {
        let plain = self.plain();
        let (shown, start) = match width {
            Some(width) => middle(&plain, width),
            None => (plain.clone(), columns(&plain)),
        };
        let dimmed = columns(&self.kind).min(start);
        let (kind, rest) = shown.split_at(char_index(&shown, dimmed));
        let style = Style::new().dimmed();
        (format!("{style}{kind}{style:#}{rest}"), columns(&shown))
    }
}

impl From<&str> for Name {
    /// Returns the name `subject`, of no kind.
    fn from(subject: &str) -> Name {
        Name::new("", subject)
    }
}

/// What a line says after its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Detail {
    /// Text, its words wrapped at the width; each of its lines starts a line.
    Text(String),
    /// Items joined by ` · `, wrapped between items, each cut at its end to the width.
    Items(Vec<String>),
    /// Fields and their values, `field value` joined by ` · `, wrapped between fields.
    Fields(Vec<(String, String)>),
    /// Fields with the value held and the value declared, `field  held → declared`, one per
    /// line; the field column is left out when every field is empty.
    Changes(Vec<(String, String, String)>),
}

impl Detail {
    /// Returns the text `text`.
    pub(crate) fn text(text: impl Into<String>) -> Detail {
        Detail::Text(text.into())
    }

    /// Returns the detail's lines, each at most `width` columns when one is given.
    fn lines(&self, width: Option<usize>) -> Vec<String> {
        match self {
            Detail::Text(text) => text
                .lines()
                .flat_map(|line| {
                    let words = line.split(' ').map(|word| atom(cut(word, width)));
                    pack(words, " ", width)
                })
                .collect(),
            Detail::Items(items) => {
                let items = items.iter().map(|item| atom(cut(item, width)));
                pack(items, " · ", width)
            }
            Detail::Fields(fields) => {
                let fields = fields.iter().map(|(field, value)| {
                    let room = width.map(|width| width.saturating_sub(columns(field) + 1));
                    atom(format!("{field} {}", cut(value, room)))
                });
                pack(fields, " · ", width)
            }
            Detail::Changes(changes) => {
                let column = changes.iter().map(|(field, ..)| columns(field)).max();
                let column = column.unwrap_or_default();
                let dim = Style::new().dimmed();
                changes
                    .iter()
                    .map(|(field, held, declared)| {
                        let lead = match column {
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
pub(crate) struct Line {
    /// What the line says of its subject.
    pub(crate) mark: Mark,
    /// The subject.
    pub(crate) name: Name,
    details: Vec<Detail>,
}

impl Line {
    /// Returns the line of `name` with `mark`, and no detail.
    pub(crate) fn new(mark: Mark, name: Name) -> Line {
        Line {
            mark,
            name,
            details: Vec::new(),
        }
    }

    /// Returns the line with `detail` after its details.
    #[must_use]
    pub(crate) fn with(mut self, detail: Detail) -> Line {
        self.details.push(detail);
        self
    }

    /// Returns the line's details on one line, unstyled, each of their lines joined by ` · `.
    pub(crate) fn summary(&self) -> String {
        let lines = self.details.iter().flat_map(|detail| detail.lines(None));
        let lines: Vec<String> = lines
            .map(|line| anstream::adapter::strip_str(&line).to_string())
            .collect();
        lines.join(" · ")
    }
}

/// Where a terminal shows output: its width, and the time now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Terminal {
    /// The terminal's columns.
    pub(crate) width: usize,
    /// The time relative times are read against.
    pub(crate) now: Timestamp,
}

/// Where output is shown: a [`Terminal`], or a stream of unlimited width, as a pipe or a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Layout(pub(crate) Option<Terminal>);

impl Layout {
    /// Returns the layout of standard output: the terminal's width and the time now when it is a
    /// terminal, and unlimited width otherwise.
    pub(crate) fn stdout() -> Layout {
        let size = terminal_size::terminal_size_of(io::stdout());
        Layout(size.map(|(terminal_size::Width(width), _)| Terminal {
            width: usize::from(width),
            now: Timestamp::now(),
        }))
    }

    /// Returns `time` as the layout shows it: relative to now on a terminal, as `12 minutes
    /// ago`, and in RFC 3339 to the second otherwise.
    pub(crate) fn time(&self, time: Timestamp) -> String {
        match self.0 {
            Some(Terminal { now, .. }) => ago(time, now),
            None => format!("{time:.0}"),
        }
    }

    /// Returns `totals`, each a total in words, joined by ` · ` and wrapped between totals at the
    /// width, indented to the mark column; `no changes` when there is none.
    pub(crate) fn totals(&self, totals: impl IntoIterator<Item = String>) -> String {
        let width = self.0.map(|terminal| terminal.width.saturating_sub(2));
        let lines = pack(totals.into_iter().map(atom), " · ", width);
        if lines.is_empty() {
            return String::from("  no changes");
        }
        lines
            .iter()
            .map(|line| format!("  {line}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Returns the table of lines whose names are `names`: the name column as wide as the longest
    /// name, on a terminal the longest that fits half its width.
    pub(crate) fn table<'a>(&self, names: impl IntoIterator<Item = &'a Name>) -> Table {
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
pub(crate) struct Table {
    name: usize,
    width: Option<usize>,
}

impl Table {
    /// Returns `line` in the table's columns: `  <mark> <name>  <detail>`, each further line of
    /// its details indented to the detail column. A name wider than its column is cut in its
    /// middle to the terminal's width, and its details start on the next line. A line with an
    /// empty name starts its details at the name column.
    pub(crate) fn line(&self, line: &Line) -> String {
        let named = !line.name.is_empty();
        let column = if named {
            MARGIN + self.name + GAP
        } else {
            MARGIN
        };
        let room = self
            .width
            .map(|width| width.saturating_sub(column).max(DETAIL));
        let (name, shown) = line
            .name
            .styled(self.width.map(|width| width.saturating_sub(MARGIN)));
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
}

impl Table {
    /// Returns `name` as a line in the table starts it, its kind dimmed, padded to the detail
    /// column: `  dev   `, without the margin.
    pub(crate) fn padded(&self, name: &Name) -> String {
        let (styled, shown) = name.styled(self.width.map(|width| width.saturating_sub(MARGIN)));
        let padding = self.name.saturating_sub(shown) + GAP;
        format!("{styled}{:padding$}", "")
    }
}

/// Returns `duration` in jiff's friendly format, as `30s` or `10m`.
pub(crate) fn duration(duration: Duration) -> String {
    SpanPrinter::new().unsigned_duration_to_string(&duration)
}

/// Returns how long before `now` `time` is, in its largest whole unit, as a span before `now`.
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

/// Returns `text` with the columns it takes.
fn atom(text: String) -> (usize, String) {
    (
        columns(&anstream::adapter::strip_str(&text).to_string()),
        text,
    )
}

/// Returns `atoms`, each its columns and its text, joined by `separator` into lines of at most
/// `width` columns, broken between atoms; one line when no width is given.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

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

    // On a terminal a time prints in its largest whole unit before now; elsewhere in RFC 3339.
    #[test]
    fn times_print_relative_on_a_terminal() {
        let time: Timestamp = "2026-12-01T01:34:29Z".parse().expect("a time");
        assert_eq!(terminal(80).time(time), "12 minutes ago");
        assert_eq!(Layout::default().time(time), "2026-12-01T01:34:29Z");
        let old: Timestamp = "2026-11-18T09:02:00Z".parse().expect("a time");
        assert_eq!(terminal(80).time(old), "1 week ago");
    }

    // A count states each mark's total in words, its verb agreeing with its noun; totals wrap
    // between totals at the width, and none is `no changes`.
    #[test]
    fn totals_are_words() {
        let count: Count = [Mark::Unchanged, Mark::Change, Mark::Unchanged]
            .into_iter()
            .collect();
        let words: Vec<String> = count.words("host").map(|word| plain(&word)).collect();
        assert_eq!(words, ["1 host changes", "2 hosts unchanged"]);
        let totals = count.words("host").chain(count.words("resource"));
        assert_eq!(
            plain(&terminal(48).totals(totals)),
            "  1 host changes · 2 hosts unchanged\n  1 resource changes · 2 resources unchanged"
        );
        assert_eq!(Layout::default().totals([]), "  no changes");
    }

    // An age is in the largest whole unit of seconds, minutes, hours and days.
    #[test]
    fn age_is_short_and_relative() {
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
}
