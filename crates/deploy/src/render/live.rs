//! [`Live`]: standard output with, on a terminal, a region indicatif redraws: a [`Bar`] per
//! piece of work, its spinner in the mark column, its name, its phase and step, and the time
//! since it started, settling into its final [`Line`]; or a [`Block`] of lines `status --watch`
//! replaces. Elsewhere a bar prints one line per phase it enters and its final line, and a block
//! prints each version in full.

use std::io::IsTerminal as _;
use std::time::Duration;

use anstream::println;
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use rustix::termios::{self, LocalModes, OptionalActions, Termios};

use super::{Detail, Layout, Line, Mark, Name, Table};

/// How often a spinner turns.
const TICK: Duration = Duration::from_millis(120);

/// Standard output laid out as its layout says, with its live region on a terminal.
#[derive(Debug, Clone)]
pub(crate) struct Live {
    layout: Layout,
    region: Option<MultiProgress>,
}

impl Live {
    /// Returns standard output laid out as `layout`, with a region where it is a terminal.
    pub(crate) fn new(layout: &Layout) -> Live {
        let region = layout
            .0
            .map(|_| MultiProgress::with_draw_target(ProgressDrawTarget::stdout()));
        Live {
            layout: *layout,
            region,
        }
    }

    /// Returns how standard output is laid out.
    pub(crate) fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Returns the bar of `name` in `table`, in `phase`, drawn below the region's other bars.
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

    /// Runs `f` with the region cleared from the terminal, as for a prompt, and draws it after.
    pub(crate) fn suspend<R>(&self, f: impl FnOnce() -> R) -> R {
        match &self.region {
            Some(multi) => multi.suspend(f),
            None => f(),
        }
    }
}

/// One piece of work in a [`Live`] region, cleared when it drops.
#[derive(Debug)]
pub(crate) struct Bar {
    live: Live,
    progress: Option<ProgressBar>,
    table: Table,
    name: Name,
    phase: String,
}

impl Bar {
    /// Enters `phase`, when it is another than the bar's: the bar's message on a terminal, and
    /// the line `  … <name>  <phase>` elsewhere.
    pub(crate) fn phase(&mut self, phase: &str) {
        if self.phase == phase {
            return;
        }
        phase.clone_into(&mut self.phase);
        match &self.progress {
            Some(progress) => progress.set_message(phase.to_owned()),
            None => {
                let line = Line::new(Mark::Working, self.name.clone()).with(Detail::text(phase));
                println!("{}", self.table.line(&line));
            }
        }
    }

    /// Shows `step`, what the phase does now, after the phase on a terminal.
    pub(crate) fn step(&self, step: &str) {
        if let Some(progress) = &self.progress {
            progress.set_message(format!("{} · {step}", self.phase));
        }
    }

    /// Clears the bar and prints `line` in its table.
    pub(crate) fn finish(mut self, line: &Line) {
        if let Some(progress) = self.progress.take() {
            progress.finish_and_clear();
        }
        self.live.print(&self.table.line(line));
    }

    /// Runs `f` with the region cleared from the terminal, as for a prompt.
    pub(crate) fn suspend<R>(&self, f: impl FnOnce() -> R) -> R {
        self.live.suspend(f)
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        if let Some(progress) = &self.progress {
            progress.finish_and_clear();
        }
    }
}

/// Lines in a [`Live`] region that each [`Block::show`] replaces. While a block is on a terminal,
/// the terminal does not echo its input: a redraw moves up from the row below the block, and an
/// echoed key, as `^C`, would move the cursor below it.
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

    /// Replaces the block's lines with `lines` where they differ; elsewhere than a terminal,
    /// prints them after a blank line.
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

    /// Leaves the lines shown as ordinary output.
    pub(crate) fn finish(self) {
        if self.live.region.is_some() {
            self.bars.iter().for_each(ProgressBar::finish_and_clear);
            self.shown.iter().for_each(|line| self.live.print(line));
        }
    }
}

/// Standard input's terminal with its echo off, given its settings back when this drops.
#[derive(Debug)]
struct Quiet(Termios);

impl Quiet {
    /// Turns off the echo of standard input's terminal; `None` where it is no terminal or its
    /// settings fail to read or write.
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
