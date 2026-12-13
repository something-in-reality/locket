//! `locket update [<INPUT>...]` relocks the locket's flake, either every input or the named
//! inputs, and prints each input whose revision changed. No host changes; `diff` and `deploy`
//! read the new `flake.lock`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde_json::Value;

use crate::line::Line;
use crate::operator::Within;
use crate::{Exit, Machine};

/// The flake's lock file in the locket's directory.
const LOCK: &str = "flake.lock";

/// Relocks `inputs` of the flake in the directory named by `within` (every input if `inputs` is
/// empty) using nix on `machine`, and writes to `out` a line for each input that changed.
///
/// # Errors
///
/// Returns an error if nix fails, or if `flake.lock` is not valid JSON.
pub(crate) async fn update(
    machine: &Machine,
    within: &Within,
    inputs: &[String],
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let directory = &within.directory()?;
    let before = locked(directory)?;
    (machine.nix().update(directory, inputs).await).context("failed to lock the flake with nix")?;
    let lines = moved(&before, &locked(directory)?);
    if lines.is_empty() {
        writeln!(out, "{}", Line::note("no inputs changed"))?;
    }
    for line in lines {
        writeln!(out, "{line}")?;
    }
    Ok(Exit::Converged)
}

/// Returns the revision of each node in the flake's lock file, which is the node's commit or the
/// hash of its NAR.
fn locked(directory: &Path) -> Result<BTreeMap<String, String>> {
    let path = directory.join(LOCK);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read `{}`", path.display()));
        }
    };
    let lock: Value =
        serde_json::from_str(&text).with_context(|| format!("invalid `{}`", path.display()))?;
    let nodes = lock
        .get("nodes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let revision = |node: &Value| {
        let locked = node.get("locked")?;
        locked
            .get("rev")
            .or_else(|| locked.get("narHash"))?
            .as_str()
            .map(str::to_owned)
    };
    Ok(nodes
        .iter()
        .filter_map(|(name, node)| Some((name.clone(), revision(node)?)))
        .collect())
}

/// Returns a line for each input whose revision in `after` differs from its revision in
/// `before`, showing both revisions.
fn moved(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<Line> {
    let moved = after
        .iter()
        .filter(|(input, revision)| before.get(*input) != Some(revision));
    moved
        .map(|(input, revision)| match before.get(input) {
            Some(was) => Line::status(
                "Updating",
                format!("{input} {} -> {}", short(was), short(revision)),
            ),
            None => Line::status("Adding", format!("{input} {}", short(revision))),
        })
        .collect()
}

/// Returns the first seven characters of `revision`, which is a commit or a NAR hash with its
/// algorithm prefix removed.
fn short(revision: &str) -> &str {
    let revision = revision.strip_prefix("sha256-").unwrap_or(revision);
    revision.get(..7).unwrap_or(revision)
}
