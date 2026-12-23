//! The tree's sources: they hold no symbolic link, so no package's `deps/` links into the WIT
//! root, and no source writes a locket interface's name and version. `nix/gate`'s step `tree`
//! checks each crate's dependencies against `nix/tree.toml` first, from cargo's metadata.

use std::path::{Path, PathBuf};

/// Returns the workspace's root.
fn top() -> PathBuf {
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    let top = own.ancestors().nth(2);
    top.expect("the crate is two directories below it")
        .to_owned()
}

/// Returns `path` relative to `top`.
fn relative(top: &Path, path: &Path) -> String {
    path.strip_prefix(top)
        .expect("a source of the workspace is below its root")
        .to_string_lossy()
        .into_owned()
}

/// Returns each symbolic link below `directory`, but not below a directory named `target`.
fn links(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", directory.display()));
    for entry in entries {
        let entry = entry.expect("an entry of a directory");
        let kind = entry.file_type().expect("the entry's type");
        if kind.is_symlink() {
            found.push(entry.path());
        } else if kind.is_dir() && entry.file_name() != "target" {
            found.extend(links(&entry.path()));
        }
    }
    found
}

/// Returns each folder of the tree at `top`, but for `target` and what is hidden.
fn folders(top: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(top).expect("the tree reads");
    let entries = entries.map(|entry| entry.expect("an entry of the tree"));
    let folders = entries.filter(|entry| {
        let name = entry.file_name();
        let kept = name != "target" && !name.to_string_lossy().starts_with('.');
        kept && entry.file_type().expect("the entry's type").is_dir()
    });
    folders.map(|entry| entry.path()).collect()
}

#[test]
fn the_sources_hold_no_symbolic_link_so_every_generator_reads_the_one_wit_root() {
    let top = &top();
    let found: Vec<PathBuf> = folders(top)
        .iter()
        .flat_map(|folder| links(folder))
        .collect();
    assert_eq!(found, Vec::<PathBuf>::new());
}

/// Returns each Rust source below `directory`, but not below a directory named `target`.
fn sources(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", directory.display()));
    for entry in entries {
        let entry = entry.expect("an entry of a directory");
        let path = entry.path();
        if path.is_dir() && entry.file_name() != "target" {
            found.extend(sources(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
    found
}

/// Returns each string literal of `text` that names one of locket's interfaces with its version,
/// such as `locket:nix/store@3.0.0`, and is not a key of a bindgen's `with`, which a colon
/// follows. `schema::interface` generates each such name from the WIT.
fn versioned_names(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("\"locket:") {
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else { break };
        let literal = &after[..end];
        let key = after[end + 1..].starts_with(':');
        if literal.contains('/') && literal.contains('@') && !key {
            found.push(literal.to_owned());
        }
        rest = &after[end + 1..];
    }
    found
}

#[test]
fn no_source_writes_a_locket_interface_by_name_and_version_but_a_bindgen_with_key() {
    let top = &top();
    let mut found = Vec::new();
    for folder in folders(top) {
        for path in sources(&folder) {
            let text = std::fs::read_to_string(&path).expect("a source reads");
            for name in versioned_names(&text) {
                found.push(format!("{}: {name}", relative(top, &path)));
            }
        }
    }
    assert_eq!(found, Vec::<String>::new());
}
