//! The tree's layering: each crate depends, as a library or a build dependency, only on the crates
//! of the trees listed in its row of `nix/tree.toml`, as reported by cargo's metadata.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use glob::Pattern;
use serde::Deserialize;

/// The part of the output of `cargo metadata --format-version 1 --no-deps` that the test reads.
#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

/// A package of the workspace.
#[derive(Deserialize)]
struct Package {
    manifest_path: PathBuf,
    dependencies: Vec<Dependency>,
}

/// A dependency of a package: its directory if it is a path dependency, and its kind, which is
/// `None` for a library.
#[derive(Deserialize)]
struct Dependency {
    path: Option<PathBuf>,
    kind: Option<String>,
}

/// Returns `path` relative to `top`, as `nix/tree.toml` names a crate.
fn relative(top: &Path, path: &Path) -> String {
    path.strip_prefix(top)
        .expect("a crate of the workspace is below its root")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn each_crate_depends_only_on_the_crates_its_row_of_nix_tree_toml_names() {
    let top = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate `tests` is below the workspace's root");
    let text = std::fs::read_to_string(top.join("nix/tree.toml")).expect("nix/tree.toml");
    let rows: BTreeMap<String, Vec<String>> = toml::from_str(&text).expect("a table of rows");
    let pattern = |text: &str| Pattern::new(text).expect("a pattern");
    let rows: Vec<(Pattern, Vec<Pattern>)> = rows
        .iter()
        .map(|(crate_, allowed)| {
            (
                pattern(crate_),
                allowed.iter().map(|text| pattern(text)).collect(),
            )
        })
        .collect();
    let printed = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps", "--locked"])
        .current_dir(top)
        .output()
        .expect("cargo metadata runs");
    assert!(
        printed.status.success(),
        "{}",
        String::from_utf8_lossy(&printed.stderr)
    );
    let metadata: Metadata = serde_json::from_slice(&printed.stdout).expect("cargo's metadata");
    let mut refused = Vec::new();
    for package in &metadata.packages {
        let directory = relative(
            top,
            package
                .manifest_path
                .parent()
                .expect("a manifest's directory"),
        );
        let allowed = rows
            .iter()
            .find(|(crate_, _)| crate_.matches(&directory))
            .map(|(_, allowed)| allowed);
        for dependency in &package.dependencies {
            let (Some(path), None | Some("build")) = (&dependency.path, dependency.kind.as_deref())
            else {
                continue;
            };
            let target = relative(top, path);
            if target == directory {
                continue;
            }
            if !allowed
                .is_some_and(|allowed| allowed.iter().any(|pattern| pattern.matches(&target)))
            {
                refused.push(format!("{directory} -> {target}"));
            }
        }
    }
    refused.sort();
    refused.dedup();
    assert_eq!(
        refused,
        Vec::<String>::new(),
        "arrows nix/tree.toml does not state"
    );
}
