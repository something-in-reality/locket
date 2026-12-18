//! Exports `wasi:cli/run`. Each run appends a line to `/state/runs`, then exits according to
//! `/state/exit`: `err` returns an error, `trap` traps, and any other content, or a missing file,
//! returns `ok`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;

wasip3::cli::command::export!(Run);

struct Run;

impl wasip3::exports::cli::run::Guest for Run {
    async fn run() -> Result<(), ()> {
        let mut runs = OpenOptions::new()
            .create(true)
            .append(true)
            .open("/state/runs")
            .map_err(drop)?;
        writeln!(runs, "run").map_err(drop)?;
        match fs::read_to_string("/state/exit").as_deref().map(str::trim) {
            Ok("err") => Err(()),
            Ok("trap") => panic!("the run traps"),
            _ => Ok(()),
        }
    }
}
