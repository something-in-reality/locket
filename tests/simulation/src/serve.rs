//! What nix does between two machines' stores: [`serve`] stands in for `nix-store --serve`, and
//! [`copy`] for a `nix copy` that reads from it.
//!
//! The two say what nix's do, each on a line: the copy asks for the closure of its paths, and then
//! for each path that its store lacks, a path after those it refers to. It adds each once it is
//! whole, so a copy that is cut short leaves what it added. It refuses a path that no trusted key
//! signed, unless the path's contents determine it, as a derivation's do.

use std::collections::BTreeSet;
use std::io;

use schema::Name;
use schema::nix::StorePath;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream, Lines};

use crate::nix::Nix;
use crate::programs::Output;

/// What a copy asks of the store it reads.
#[derive(Debug, Serialize, Deserialize)]
enum Ask {
    /// The [`Info`] of each path of the closure of these, each after the paths it refers to.
    Closure(Vec<StorePath>),
    /// The contents of a path, a line that names it.
    Contents(StorePath),
}

/// What a store says of one of its paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Info {
    /// The path.
    pub(crate) path: StorePath,
    /// Whether the path's contents determine it.
    pub(crate) addressed: bool,
    /// The public key of each key that signed the path, as nix writes it.
    pub(crate) signers: BTreeSet<String>,
}

/// Answers what a copy asks of the store of `machine`, until `asked` ends, as `nix-store --serve`
/// does.
///
/// # Errors
///
/// Returns the error of `answers`, once the copy has ended.
pub(crate) async fn serve(
    nix: &Nix,
    machine: &Name,
    asked: DuplexStream,
    answers: &mut DuplexStream,
) -> io::Result<Output> {
    let mut asked = BufReader::new(asked).lines();
    while let Some(line) = asked.next_line().await? {
        let missing = |path: &StorePath| format!("error: path '{path}' is not valid");
        let answer = match serde_json::from_str(&line)? {
            Ask::Closure(paths) => {
                if let Some(path) = paths.iter().find(|path| !nix.holds(machine, path)) {
                    return Ok(Output::failed(&missing(path), 1));
                }
                serde_json::to_string(&nix.closure(machine, &paths))?
            }
            Ask::Contents(path) => {
                nix.sent(machine).await;
                if !nix.holds(machine, &path) {
                    return Ok(Output::failed(&missing(&path), 1));
                }
                path.to_string()
            }
        };
        say(answers, &answer).await?;
    }
    Ok(Output::ok(Vec::new()))
}

/// Runs the shell with `words`, where they are the script that joins its standard streams to a `nix
/// copy`: the copy asks on `asks` and reads the answers from `answered`.
///
/// # Errors
///
/// Returns the error of `asks`, once the other store has ended.
pub(crate) async fn copy(
    nix: &Nix,
    machine: &Name,
    words: &[&str],
    answered: DuplexStream,
    asks: &mut DuplexStream,
) -> io::Result<Output> {
    let unmodelled = || Ok(Output::failed("sh: an invocation not modelled", 127));
    let ["-c", script, _, words @ ..] = words else {
        return unmodelled();
    };
    let Some(copy) = words.iter().position(|word| *word == "copy") else {
        return unmodelled();
    };
    if !script.contains("--from 'ssh://localhost?remote-program=") {
        return unmodelled();
    }
    let (trusted, paths) = match &words[copy + 1..] {
        ["--option", "trusted-public-keys", key, paths @ ..] => (Some(*key), paths),
        paths => (None, paths),
    };
    if !nix.answers(machine) {
        let socket = "/nix/var/nix/daemon-socket/socket";
        let refused = format!("error: cannot connect to socket at '{socket}'");
        return Ok(Output::failed(&refused, 1));
    }
    let paths = paths.iter().map(|path| path.parse());
    let paths = paths.collect::<Result<_, _>>().map_err(io::Error::other)?;
    let ended = || Ok(Output::failed("error: unexpected end-of-file", 1));
    let mut answered = BufReader::new(answered).lines();
    let Some(closure) = ask(asks, &mut answered, &Ask::Closure(paths)).await? else {
        return ended();
    };
    let closure: Vec<Info> = serde_json::from_str(&closure)?;
    for info in closure {
        if nix.holds(machine, &info.path) {
            continue;
        }
        let path = &info.path;
        let Some(contents) = ask(asks, &mut answered, &Ask::Contents(path.clone())).await? else {
            return ended();
        };
        if contents != path.as_str() {
            let changed = format!("error: hash mismatch importing path '{path}'");
            return Ok(Output::failed(&changed, 1));
        }
        if !info.addressed && !trusted.is_some_and(|key| info.signers.contains(key)) {
            let unsigned = format!(
                "error: cannot add path '{path}' because it lacks a signature by a trusted key"
            );
            return Ok(Output::failed(&unsigned, 1));
        }
        nix.copy(machine, info)?;
    }
    Ok(Output::ok(Vec::new()))
}

/// Writes `ask` to `asks` and returns the line that answers it, or `None` where the answers end
/// before it is whole.
async fn ask(
    asks: &mut DuplexStream,
    answered: &mut Lines<BufReader<DuplexStream>>,
    ask: &Ask,
) -> io::Result<Option<String>> {
    say(asks, &serde_json::to_string(ask)?).await?;
    answered.next_line().await
}

/// Writes `line` and a newline to `to`.
async fn say(to: &mut DuplexStream, line: &str) -> io::Result<()> {
    to.write_all(format!("{line}\n").as_bytes()).await
}
