//! The document is a known answer: `tests/document/<host>.json` is what each host of lock's
//! fixture cluster renders, and `generic.json` the generic system's. `BLESS=1` rewrites them.

use std::fs;
use std::path::PathBuf;

use build::Document;
use lock::Declaration;
use nix::System;

fn here() -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "document"]
        .iter()
        .collect()
}

/// Holds `document` to the committed rendering `name`.
fn known(name: &str, document: &Document) {
    let path = here().join(format!("{name}.json"));
    let rendered = serde_json::to_string_pretty(document).expect("a document renders") + "\n";
    if std::env::var_os("BLESS").is_some() {
        fs::create_dir_all(here()).expect("the directory");
        fs::write(&path, &rendered).expect("blessing");
    }
    let committed = fs::read_to_string(&path).expect("the committed document");
    assert_eq!(
        committed,
        rendered,
        "{} is not the document; BLESS=1 rewrites it",
        path.display()
    );
}

#[test]
fn document_is_the_known_answer() {
    let cluster: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "..",
        "lock",
        "tests",
        "fixture",
        "clusters",
        "dev",
    ]
    .iter()
    .collect();
    let declaration = Declaration::open(cluster).expect("the fixture");
    for (name, _) in declaration.hosts() {
        let document = Document::new(&declaration, name).expect("the document");
        known(name.as_str(), &document);
    }
    known(
        "generic",
        &Document::generic(System::Aarch64Linux, declaration.nixpkgs()),
    );
}
