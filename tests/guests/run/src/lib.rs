//! Exports `wasi:cli/run`: each run appends a line to `/data/runs`, then ends as `/data/exit`
//! says: `err` returns an error, `trap` traps, and anything else, or no file, returns `ok`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;

wasip3::cli::command::export!(Run);

struct Run;

impl wasip3::exports::cli::run::Guest for Run {
    async fn run() -> Result<(), ()> {
        let mut runs = OpenOptions::new()
            .create(true)
            .append(true)
            .open("/data/runs")
            .map_err(drop)?;
        writeln!(runs, "run").map_err(drop)?;
        match fs::read_to_string("/data/exit").as_deref().map(str::trim) {
            Ok("err") => Err(()),
            Ok("trap") => panic!("the run traps"),
            _ => Ok(()),
        }
    }
}
