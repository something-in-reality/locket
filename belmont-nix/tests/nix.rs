//! The surface against nix's own formats and, where nix is on `PATH`, against
//! nix itself.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use belmont_nix::{FlakeRef, NarInfo, PathInfo};
use futures_util::{Stream, StreamExt as _};
use protocol::StorePath;

/// A narinfo belmont's binary cache serves, held byte for byte.
const NARINFO: &str = include_str!("fixture/hello.narinfo");

/// A `nix path-info --recursive --json --json-format 1` answer, as nix printed
/// it: one path with a deriver, references and a signature, one with a content
/// address and neither.
const PATH_INFO: &str = include_str!("fixture/path-info.json");

/// Returns whether this machine has a nix to run.
///
/// Every test that runs one is written against a real nix and skips where
/// there is none, so the suite is the same suite inside the flake's sandbox
/// and outside it.
fn has_nix() -> bool {
    Command::new("nix")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Returns `text` as the store paths and infos nix answered.
fn answered(text: &str) -> BTreeMap<StorePath, PathInfo> {
    serde_json::from_str(text).expect("nix's own answer")
}

#[test]
fn a_narinfo_renders_the_exact_text_nix_parses() {
    let answers = answered(PATH_INFO);
    let (path, info) = answers
        .iter()
        .find(|(path, _)| path.name() == "zlib-1.3.2")
        .expect("the path with a signature");
    // The fixture is what pins the text; these are the values belmont's cache
    // renders one from.
    let rendered = NarInfo {
        path: "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0"
            .parse()
            .expect("a store path"),
        url: format!("nar/{}.nar", "0b".repeat(32)),
        info: PathInfo {
            nar_hash: "sha256-3HqjksZRNn6+KfY+8BAZXu3AmdR3Ndy+vlpYzw7wQi8="
                .parse()
                .expect("a hash"),
            nar_size: 8848,
            references: [
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-glibc-2.39",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0",
            ]
            .iter()
            .map(|base| StorePath::from_base_name(base).expect("a store path"))
            .collect(),
            signatures: vec![
                "cluster:yAmLy1DqHoaHyx+cNR/7ak9szhj7zh7WL5A1maqH/9Q="
                    .parse()
                    .expect("a signature"),
            ],
            ca: None,
        },
    };
    assert_eq!(rendered.to_string(), NARINFO);

    // A real path's real fields render the same way, the signature included.
    let real = NarInfo {
        path: path.clone(),
        url: format!("nar/{}.nar", "0c".repeat(32)),
        info: info.clone(),
    };
    assert_eq!(
        real.to_string(),
        format!(
            "StorePath: {path}\n\
             URL: nar/{url}.nar\n\
             Compression: none\n\
             NarHash: sha256-UVOECaiCJk6V0HCzUE+HUZCJV6fzXPZ6ESnPZRyVVyM=\n\
             NarSize: 110256\n\
             References: {base}\n\
             Sig: cache.nixos.org-1:oYUa4q6KFQIG9lAf9RNegkb2vz+usNz6gv2tXboPpSBetyGo4ZBnndbIRWfqpr8LcncoVb+oupA5kfh2D/NXBg==\n",
            url = "0c".repeat(32),
            base = path.base_name(),
        )
    );
}

// The `path-info` document declares every value nullable, so it is read that
// way and a null is refused naming the path rather than as a serde message
// naming neither.
#[test]
fn a_path_info_answer_carries_every_field_a_narinfo_needs() {
    let answers = answered(PATH_INFO);
    assert_eq!(answers.len(), 2);
    let addressed = answers
        .values()
        .find(|info| info.ca.is_some())
        .expect("a content-addressed path");
    assert_eq!(
        addressed.ca.expect("a content address").to_string(),
        "fixed:r:sha256:1awacw77mwh0fl6wrfv879nyymxc341bzcv7fyn7q09mc3cqwr48"
    );
    assert_eq!(addressed.nar_size, 128);
    assert!(addressed.references.is_empty());
    assert!(addressed.signatures.is_empty());

    let empty: BTreeMap<StorePath, Option<PathInfo>> =
        serde_json::from_str(r#"{"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0":null}"#)
            .expect("nix's own answer");
    assert_eq!(empty.len(), 1);
    assert!(empty.values().all(Option::is_none));
}

// Every value a `PathInfo` carries renders back exactly as nix wrote it, so a
// record published from a parsed answer says what the unparsed answer said.
#[test]
fn every_value_renders_back_as_nix_wrote_it() {
    let raw: serde_json::Value = serde_json::from_str(PATH_INFO).expect("nix's own answer");
    let answers = answered(PATH_INFO);
    assert_eq!(answers.len(), raw.as_object().expect("an object").len());
    for (path, info) in &answers {
        let wrote = &raw[path.to_string()];
        assert_eq!(info.nar_hash.to_string(), wrote["narHash"], "{path}");
        assert_eq!(
            info.ca.map(|ca| ca.to_string()),
            wrote["ca"].as_str().map(str::to_owned),
            "{path}"
        );
        let signatures: Vec<String> = info.signatures.iter().map(ToString::to_string).collect();
        assert_eq!(
            serde_json::to_value(&signatures).expect("a list"),
            wrote["signatures"],
            "{path}"
        );
        let references: Vec<String> = info.references.iter().map(ToString::to_string).collect();
        assert_eq!(
            serde_json::to_value(&references).expect("a list"),
            wrote["references"],
            "{path}"
        );
        assert_eq!(info.nar_size, wrote["narSize"].as_u64().expect("a size"));
    }
}

// A NAR is never whole in memory, and the stream is what a blob store takes.
#[tokio::test]
async fn a_dump_is_a_stream_a_blob_store_takes() {
    fn takes<S: Stream<Item = io::Result<bytes::Bytes>> + Send + Sync + 'static>(_: S) {}
    if !has_nix() {
        return skipped();
    }
    let path: StorePath = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0"
        .parse()
        .expect("a store path");
    takes(belmont_nix::dump(&path).expect("nix-store started"));
}

// The durability property: a run that did not produce a whole NAR ends its
// stream on an error rather than on its end, so a consumer that stops at the
// first error stores no blob and takes no tag.
#[tokio::test]
async fn a_dump_that_did_not_finish_ends_on_a_refusal() {
    if !has_nix() {
        return skipped();
    }
    let path: StorePath = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0"
        .parse()
        .expect("a store path");
    let dump = std::pin::pin!(belmont_nix::dump(&path).expect("nix-store started"));
    let items: Vec<io::Result<bytes::Bytes>> = dump.collect().await;
    let (last, bytes) = items.split_last().expect("at least the refusal");
    let err = last.as_ref().expect_err("a path no store holds");
    // proc's own refusal rides out as the source, so nix's words reach a
    // consumer that only ever sees an `io::Error`.
    let refusal = format!("{err}: {}", err.get_ref().expect("nix's refusal"));
    assert!(refusal.contains("nix-store"), "{refusal}");
    assert!(
        bytes
            .iter()
            .all(|chunk| chunk.as_ref().is_ok_and(|chunk| !chunk.is_empty())),
        "a chunk before the refusal was empty"
    );
}

// The whole loop against a real nix: nix holds a path, belmont reads it, dumps
// it, renders the narinfo, and nix substitutes the path back out of a store
// made of nothing but those two files.
#[tokio::test]
async fn nix_substitutes_a_path_from_a_cache_belmont_wrote() {
    if !has_nix() {
        return skipped();
    }
    let dir = tempfile::tempdir().expect("tempdir");
    // A store refuses a symlinked parent, and a macOS `/tmp` is one.
    let root = dir.path().canonicalize().expect("a real directory");
    let (cache, dest, source) = (root.join("cache"), root.join("dest"), root.join("source"));
    std::fs::create_dir_all(cache.join("nar")).expect("cache");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(source.join("greeting"), "belmont round trip\n").expect("greeting");

    let Some(path) = added(&source) else {
        return skipped();
    };
    let answers = belmont_nix::path_info(&path).await.expect("nix answers");
    let info = answers.get(&path).expect("the path itself").clone();

    let mut nar = std::pin::pin!(belmont_nix::dump(&path).expect("nix-store started"));
    let mut bytes = Vec::new();
    while let Some(chunk) = nar.next().await {
        bytes.extend_from_slice(&chunk.expect("a chunk"));
    }
    assert_eq!(bytes.len() as u64, info.nar_size);
    std::fs::write(cache.join("nar/blob.nar"), &bytes).expect("nar");
    std::fs::write(
        cache.join("nix-cache-info"),
        "StoreDir: /nix/store\nPriority: 30\n",
    )
    .expect("cache info");
    let narinfo = NarInfo {
        path: path.clone(),
        url: "nar/blob.nar".to_owned(),
        info,
    };
    std::fs::write(
        cache.join(format!("{}.narinfo", path.digest())),
        narinfo.to_string(),
    )
    .expect("narinfo");

    let copied = Command::new("nix")
        .arg("copy")
        .arg("--from")
        .arg(format!("file://{}", cache.display()))
        .arg("--to")
        .arg(&dest)
        .arg("--no-check-sigs")
        .arg(path.to_string())
        .output()
        .expect("nix copy runs");
    assert!(
        copied.status.success(),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    // nix verified the NarHash and NarSize belmont wrote on its way in.
    assert_eq!(
        std::fs::read_to_string(
            dest.join(
                PathBuf::from(&path)
                    .strip_prefix("/")
                    .expect("an absolute path")
            )
            .join("greeting")
        )
        .expect("the substituted path"),
        "belmont round trip\n"
    );
}

// The fetcher is nix's own, so a reference it cannot resolve rides out
// carrying the command line and nix's words.
#[tokio::test]
async fn a_reference_nix_cannot_fetch_is_refused_in_nixs_own_words() {
    if !has_nix() {
        return skipped();
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let absent = FlakeRef::git(&format!("file://{}/absent.git", dir.path().display()));
    let err = belmont_nix::prefetch(&absent)
        .await
        .expect_err("no repository")
        .to_string();
    assert!(err.contains("\"flake\" \"prefetch\""), "{err}");
}

// A closure nix cannot walk is nix's own refusal, carrying nix's words: under
// `--recursive` nix exits nonzero rather than answering `null`, which it does
// for a bare `path-info`.
#[tokio::test]
async fn a_path_nix_cannot_answer_for_is_refused_in_nixs_own_words() {
    if !has_nix() {
        return skipped();
    }
    let path: StorePath = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello-1.0"
        .parse()
        .expect("a store path");
    let err = belmont_nix::path_info(&path)
        .await
        .expect_err("a path no store holds")
        .to_string();
    assert!(err.contains(&path.to_string()), "{err}");
    assert!(err.contains("is not valid"), "{err}");
}

/// Adds `dir` to this machine's store, or `None` where the daemon will not
/// take it.
fn added(dir: &Path) -> Option<StorePath> {
    let out = Command::new("nix")
        .args(["store", "add-path", "--name", "belmont-nix-fixture"])
        .arg(dir)
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    String::from_utf8(out.stdout).ok()?.trim().parse().ok()
}

/// Says the run needed a nix this machine does not have.
fn skipped() {
    eprintln!("skipped: no nix on PATH");
}
