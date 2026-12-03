//! [`Live`]: the lines `deploy` redraws while hosts build and switch and accounts change. On a
//! terminal each piece of work is one [`Bar`], indicatif's spinner line: its mark column a
//! spinner, its name, its phase and the step inside it, and the time since it started; a bar
//! settles into its final [`Line`] when the work ends. Elsewhere a bar prints one plain line per
//! phase it enters, and its final line.

use std::io::IsTerminal as _;
use std::time::Duration;

use anstream::println;
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use rustix::termios::{self, LocalModes, OptionalActions, Termios};

use crate::layout::{Detail, Layout, Line, Mark, Name, Table};

/// How often a spinner turns.
const TICK: Duration = Duration::from_millis(120);

/// Standard output as `layout` lays it out, with its live region on a terminal; no region
/// elsewhere.
#[derive(Debug, Clone)]
pub(crate) struct Live {
    layout: Layout,
    region: Option<MultiProgress>,
}

impl Live {
    /// Returns standard output laid out as `layout`: its region redrawn on a terminal, absent
    /// elsewhere.
    pub(crate) fn new(layout: &Layout) -> Live {
        let region =
            (layout.0).map(|_| MultiProgress::with_draw_target(ProgressDrawTarget::stdout()));
        Live {
            layout: *layout,
            region,
        }
    }

    /// Returns how standard output is laid out.
    pub(crate) fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Returns the bar of `name` in `table`, in `phase`: drawn below the region's other bars on
    /// a terminal, and printing nothing elsewhere.
    pub(crate) fn bar(&self, table: Table, name: &Name, phase: &str) -> Bar {
        let progress = self.region.as_ref().map(|multi| {
            let style =
                ProgressStyle::with_template("  {spinner:.dim} {prefix}{wide_msg} {elapsed:.dim}")
                    .expect("the template parses")
                    .tick_chars("⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ ");
            let bar = multi.add(
                ProgressBar::new_spinner()
                    .with_style(style)
                    .with_prefix(table.padded(name))
                    .with_message(phase.to_owned()),
            );
            bar.enable_steady_tick(TICK);
            bar
        });
        Bar {
            live: self.clone(),
            progress,
            table,
            name: name.clone(),
            phase: phase.to_owned(),
        }
    }

    /// Prints `text` and a newline above the region's bars.
    pub(crate) fn print(&self, text: &str) {
        self.suspend(|| println!("{text}"));
    }

    /// Runs `f` with the region's bars cleared from the terminal, as for a prompt, and draws them
    /// again after.
    pub(crate) fn suspend<R>(&self, f: impl FnOnce() -> R) -> R {
        match &self.region {
            Some(multi) => multi.suspend(f),
            None => f(),
        }
    }
}

/// A block of text in a [`Live`] region that `status --watch` redraws: one terminal line per text
/// line. Elsewhere each version of the block prints in full, separated by a blank line.
///
/// While a block is on a terminal, the terminal does not echo its input: a redraw moves up from
/// the row below the block's last line, which indicatif fills to the terminal's width, and an
/// echoed key, as `^C`, would move the cursor to a row below it.
#[derive(Debug)]
pub(crate) struct Block {
    live: Live,
    bars: Vec<ProgressBar>,
    shown: Vec<String>,
    _quiet: Option<Quiet>,
}

impl Block {
    /// Returns an empty block in `live`.
    pub(crate) fn new(live: Live) -> Block {
        let quiet = live.region.as_ref().and_then(|_| Quiet::new());
        Block {
            live,
            bars: Vec::new(),
            shown: Vec::new(),
            _quiet: quiet,
        }
    }

    /// Replaces the block's text with `lines`, when they differ from the lines shown.
    pub(crate) fn show(&mut self, lines: Vec<String>) {
        if lines == self.shown {
            return;
        }
        match &self.live.region {
            Some(multi) => {
                if self.bars.len() != lines.len() {
                    self.bars.iter().for_each(ProgressBar::finish_and_clear);
                    let style = ProgressStyle::with_template("{msg}").expect("the template parses");
                    let bar = || multi.add(ProgressBar::new_spinner().with_style(style.clone()));
                    self.bars = lines.iter().map(|_| bar()).collect();
                }
                for (bar, line) in self.bars.iter().zip(&lines) {
                    bar.set_message(line.clone());
                    bar.tick();
                }
            }
            None => {
                if !self.shown.is_empty() {
                    println!();
                }
                lines.iter().for_each(|line| println!("{line}"));
            }
        }
        self.shown = lines;
    }

    /// Leaves the lines shown as ordinary output, ending the redraw.
    pub(crate) fn finish(self) {
        if self.live.region.is_some() {
            self.bars.iter().for_each(ProgressBar::finish_and_clear);
            self.shown.iter().for_each(|line| self.live.print(line));
        }
    }
}

/// Standard input's terminal with its echo off, and the settings it had, which it takes again
/// when this drops.
#[derive(Debug)]
struct Quiet(Termios);

impl Quiet {
    /// Turns off the echo of standard input's terminal; `None` when standard input is no
    /// terminal or its settings fail to read or write, so the echo is as it was.
    fn new() -> Option<Quiet> {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            return None;
        }
        let held = termios::tcgetattr(&stdin).ok()?;
        let mut quiet = held.clone();
        quiet.local_modes.remove(LocalModes::ECHO);
        termios::tcsetattr(&stdin, OptionalActions::Now, &quiet).ok()?;
        Some(Quiet(held))
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        // The terminal keeps the echo off where its settings fail to write; nothing else can.
        termios::tcsetattr(std::io::stdin(), OptionalActions::Now, &self.0).ok();
    }
}

/// One piece of work in a [`Live`] region: its name in its table, and the phase it is in.
#[derive(Debug)]
pub(crate) struct Bar {
    live: Live,
    progress: Option<ProgressBar>,
    table: Table,
    name: Name,
    phase: String,
}

impl Bar {
    /// Enters `phase`: the bar's message on a terminal, and elsewhere the line
    /// `… <name>  <phase>`, printed when the phase is another than the bar's.
    pub(crate) fn phase(&mut self, phase: &str) {
        if self.phase == phase {
            return;
        }
        phase.clone_into(&mut self.phase);
        match &self.progress {
            Some(progress) => progress.set_message(phase.to_owned()),
            None => println!("{}", self.printed()),
        }
    }

    /// Returns the line a bar prints of its phase where standard output is no terminal:
    /// `  … <name>  <phase>`.
    pub(crate) fn printed(&self) -> String {
        let line = Line::new(Mark::Working, self.name.clone()).with(Detail::text(&self.phase));
        self.table.line(&line)
    }

    /// Shows `step`, what the phase is doing now, after the phase on a terminal; nothing
    /// elsewhere.
    pub(crate) fn step(&self, step: &str) {
        if let Some(progress) = &self.progress {
            progress.set_message(format!("{} · {step}", self.phase));
        }
    }

    /// Settles the bar into `line`: the bar cleared and `line` printed in its table.
    pub(crate) fn finish(self, line: &Line) {
        if let Some(progress) = &self.progress {
            progress.finish_and_clear();
        }
        self.live.print(&self.table.line(line));
    }

    /// Runs `f` with the region's bars cleared from the terminal, as for a prompt.
    pub(crate) fn suspend<R>(&self, f: impl FnOnce() -> R) -> R {
        self.live.suspend(f)
    }

    /// Clears the bar, printing nothing.
    pub(crate) fn clear(self) {
        drop(self);
    }
}

impl Drop for Bar {
    /// Clears the bar from the terminal.
    fn drop(&mut self) {
        if let Some(progress) = &self.progress {
            progress.finish_and_clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Where standard output is no terminal, a bar draws nothing and prints the line of each
    // phase it enters, in its table's columns.
    #[test]
    fn a_bar_prints_its_phases_to_a_pipe() {
        let layout = Layout::default();
        let names = [Name::from("dev"), Name::from("laptop")];
        let table = layout.table(&names);
        let mut bar = Live::new(&layout).bar(table, &names[0], "building");
        assert!(bar.progress.is_none());
        assert_eq!(
            anstream::adapter::strip_str(&bar.printed()).to_string(),
            "  … dev     building"
        );
        bar.phase("switching");
        assert_eq!(
            anstream::adapter::strip_str(&bar.printed()).to_string(),
            "  … dev     switching"
        );
    }
}
