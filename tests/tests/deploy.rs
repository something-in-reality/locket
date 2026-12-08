//! `deploy` end to end, with `nix` and `nix-store` answering what they answered when recorded:
//! the locket's files evaluate to a declaration, which `deploy` publishes and a host's kernel
//! applies.

use std::path::Path;

use kernel::proc::Command;
use kernel::test::Output;
use locket::declaration::{Hosts, Mode, Platform, Setting, Source};
use locket::deploy::{Request, Requirements, Response};
use locket::{Blob, Client as _, Hash, nix};
use tests::{eventually, locket, read, retried, start, wasm};

/// The locket's directory, in the operator's root.
const DIRECTORY: &str = "/locket";

/// The locket's `locket.toml`.
const MANIFEST: &str = r#"
name = "test"

[hosts.one]
platform = "x86_64-linux"
modules = ["base"]

[components.log]
hosts = ["one"]
grants = { state = true }

[components.blob]
hosts = ["one"]
grants = { state = true }

[components.deploy]
hosts = "operator"
settings = { directory = "/locket", key = "/locket/key", components = "/locket/components" }

[components.deploy.grants]
filesystem = { "/locket" = "read" }
proc = ["nix", "nix-store"]
"#;

/// The derivation of `one`'s system, as `nix eval` named it.
const SYSTEM: &str = "/nix/store/4y1cdyiqp8avqp2r6c0d4fwjz8a09cyr-nixos-system-one-25.11.drv";

/// What `nix eval` printed for the locket's flake.
const EVALUATION: &str = r#"{"hosts":{"one":{"system":"/nix/store/4y1cdyiqp8avqp2r6c0d4fwjz8a09cyr-nixos-system-one-25.11.drv","requirements":{"names":[],"records":[],"buckets":{},"tcp":[],"udp":[]}}},"components":{}}"#;

/// What `nix-store --query --requisites` printed for [`SYSTEM`].
const REQUISITES: &str = "/nix/store/9k0l4a2b6vmmxr2v3h4f8q1n0zj5s7cd-builder.sh
/nix/store/4y1cdyiqp8avqp2r6c0d4fwjz8a09cyr-nixos-system-one-25.11.drv
";

/// Returns what `nix-store --export` printed for [`REQUISITES`].
fn export() -> Vec<u8> {
    let mut export = Vec::new();
    for (i, path) in REQUISITES.lines().enumerate() {
        export.extend_from_slice(&u64::try_from(i).unwrap_or_default().to_le_bytes());
        export.extend_from_slice(path.as_bytes());
        export.extend(std::iter::repeat_n(0x6e, 1024));
    }
    export
}

/// Answers a command of `nix`: the evaluation of the locket's flake.
async fn nix(command: Command, _: Vec<u8>) -> Output {
    let arguments = &command.arguments;
    let flake = format!("{DIRECTORY}#locket");
    if !(arguments.iter().any(|argument| argument == "eval") && arguments.contains(&flake)) {
        return refused(&command);
    }
    Output {
        stdout: EVALUATION.into(),
        ..Output::default()
    }
}

/// Answers a command of `nix-store`: the requisites of [`SYSTEM`], and their export.
async fn nix_store(command: Command, _: Vec<u8>) -> Output {
    let arguments: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
    let requisites: Vec<&str> = REQUISITES.lines().collect();
    let stdout = match arguments.split_first() {
        Some((&"--query", ["--requisites", SYSTEM])) => REQUISITES.into(),
        Some((&"--export", paths)) if paths == requisites => export(),
        _ => return refused(&command),
    };
    Output {
        stdout,
        ..Output::default()
    }
}

/// Returns the output of a command no recording holds.
fn refused(command: &Command) -> Output {
    Output {
        stderr: format!("unrecorded: {} {:?}", command.program, command.arguments).into_bytes(),
        status: 1,
        ..Output::default()
    }
}

/// Writes the locket's files to `directory`: `locket.toml`, the key, and each of locket's own
/// components with its world.
fn write_files(directory: &Path, key: &str) {
    let write = |path: &Path, contents: &[u8]| {
        std::fs::create_dir_all(path.parent().expect("a file has a directory"))
            .expect("the directory is created");
        std::fs::write(path, contents).expect("the file is written");
    };
    write(&directory.join("locket.toml"), MANIFEST.as_bytes());
    write(&directory.join("key"), format!("{key}\n").as_bytes());
    let worlds = Path::new(env!("CARGO_MANIFEST_DIR")).join("../components");
    for name in ["log", "blob", "deploy"] {
        let component = directory.join("components").join(name);
        write(&component.join("component.wasm"), &read(name));
        let world = std::fs::read(worlds.join(name).join("world.wit")).expect("the world reads");
        write(&component.join("world.wit"), &world);
    }
}

#[tokio::test(start_paused = true)]
async fn deploy_evaluates_the_files_publishes_the_declaration_and_a_host_applies_it() {
    let builder = locket(10, &["one"])
        .component("deploy", wasm("deploy"), Hosts::Operator)
        .edit("deploy", |deploy| {
            let grants = &mut deploy.grants;
            grants.filesystem.insert(DIRECTORY.into(), Mode::Read);
            grants.proc = vec!["nix".into(), "nix-store".into()];
            let settings = [
                ("directory", DIRECTORY.to_owned()),
                ("key", format!("{DIRECTORY}/key")),
                ("components", format!("{DIRECTORY}/components")),
            ];
            for (name, value) in settings {
                deploy.settings.insert(name.into(), Setting::Value(value));
            }
        })
        .program("nix", nix)
        .program("nix-store", nix_store);
    let locket = start(builder).await;
    let directory = locket.directories("operator").root.join("locket");
    write_files(&directory, &locket.root().to_hex());
    locket.running().await;

    let operator = locket.operator();
    let evaluate = Request::Evaluate;
    let evaluated = retried("the evaluation", || operator.send(&evaluate)).await;
    let Response::Evaluated {
        declaration,
        machines,
        requirements,
    } = evaluated
    else {
        panic!("an evaluation: {evaluated:?}");
    };
    assert!(machines.is_empty(), "{machines:?}");
    assert_eq!(requirements.get("one"), Some(&Requirements::default()));
    let one = &declaration.hosts["one"];
    assert_eq!(one.id, locket.declaration().hosts["one"].id);
    assert_eq!(one.platform, Platform::X86_64Linux);
    let export = export();
    let closure = Blob {
        hash: Hash::of(&export),
        size: export.len() as u64,
        media_type: nix::EXPORT.into(),
    };
    let system = nix::Derivation {
        path: SYSTEM.into(),
        platform: Platform::X86_64Linux,
        closure: closure.clone(),
    };
    assert_eq!(one.system, Some(system));
    for name in ["log", "blob", "deploy"] {
        let wasm = read(name);
        let source = &declaration.components[name].source;
        let Source::Blob(blob) = source else {
            panic!("`{name}` is a blob: {source:?}");
        };
        assert_eq!(blob.hash, Hash::of(&wasm), "`{name}`");
    }
    assert_eq!(declaration.components["deploy"].hosts, Hosts::Operator);
    let stat = locket::blob::Request::Stat(closure.hash);
    let held = retried("the closure's stat", || operator.send(&stat)).await;
    assert_eq!(held, locket::blob::Response::Stat(Some(closure)));

    let publish = Request::Publish(declaration.clone());
    let published = retried("the publish", || operator.send(&publish)).await;
    let Response::Published(offset) = published else {
        panic!("a publish: {published:?}");
    };
    let host = locket.host("one");
    let applied = || (host.status().declaration == Some(offset)).then_some(());
    eventually("`one` applies the declaration", applied).await;
    assert_eq!(host.declaration().as_deref(), Some(&*declaration));
    locket.running().await;
}
