//! `locket update [<INPUT>...]`: the locket's flake locked again, every input or the inputs
//! named, and each input whose revision moved, shown. No host changes; `diff` and `deploy` read
//! the new `flake.lock`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use serde_json::Value;

use crate::render::{Line, Mark};

/// The flake's lock file in the locket's directory.
const LOCK: &str = "flake.lock";

/// Locks again the inputs `inputs` of the flake in `directory`, every input where it is empty,
/// with nix, and writes to `out` a line for each input that moved.
///
/// # Errors
///
/// Returns an error where nix fails, or `flake.lock` does not read as JSON.
pub async fn run(directory: &Path, inputs: &[String], out: &mut (dyn Write + Send)) -> Result<()> {
    let before = locked(directory)?;
    let mut command = tokio::process::Command::new("nix");
    command
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
            "update",
        ])
        .args(inputs)
        .arg("--flake")
        .arg(directory)
        .kill_on_drop(true);
    let output = command.output().await.context("failed to run nix")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last: Vec<&str> = stderr.lines().rev().take(10).collect();
        bail!(
            "nix failed to lock the flake: {}",
            last.into_iter().rev().collect::<Vec<_>>().join("\n")
        );
    }
    let lines = moved(&before, &locked(directory)?);
    if lines.is_empty() {
        writeln!(out, "every input is locked as it was")?;
    }
    for line in lines {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

/// Returns the revision of each node of the flake's lock file: its commit, or its NAR's hash.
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

/// Returns a line for each input whose revision `after` differs from `before`'s, with both.
fn moved(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<Line> {
    let moved = after
        .iter()
        .filter(|(input, revision)| before.get(*input) != Some(revision));
    moved
        .map(|(input, revision)| {
            let was = before.get(input).map_or("-", |revision| short(revision));
            Line::new(
                Mark::Change,
                format!("{input}: {was} -> {}", short(revision)),
            )
        })
        .collect()
}

/// Returns the first seven characters of `revision`, a commit or a NAR hash without its
/// algorithm.
fn short(revision: &str) -> &str {
    let revision = revision.strip_prefix("sha256-").unwrap_or(revision);
    revision.get(..7).unwrap_or(revision)
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    // Each input that moved is shown by its first seven characters before and after; one that
    // is new has no revision before.
    #[test]
    fn each_input_that_moved_is_shown_by_its_revisions() {
        let before = BTreeMap::from([
            (
                "nixpkgs".to_owned(),
                "e713fda5c1d1f4a4d3c0d8b26d1f9d0b5a1c2e3f".to_owned(),
            ),
            (
                "locket".to_owned(),
                "sha256-xGE8dfzjbWHHBekBW4Vol8k=".to_owned(),
            ),
        ]);
        let mut after = before.clone();
        after.insert("nixpkgs".into(), "0123456789abcdef".into());
        after.insert("crane".into(), "fedcba9876543210".into());
        let shown: String = moved(&before, &after)
            .iter()
            .map(|line| format!("{}\n", anstream::adapter::strip_str(&line.to_string())))
            .collect();
        expect![[r#"
            ~ crane: - -> fedcba9
            ~ nixpkgs: e713fda -> 0123456
        "#]]
        .assert_eq(&shown);
    }
}
