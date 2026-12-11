//! `locket new [NAME]`: a locket, its directory written here; and `locket new app <name>`: an
//! app, a component in a repository of its own, in a new directory of its name.
//!
//! A locket's directory is a standard flake whose outputs are locket's function of it, its
//! `locket.toml` with its name and the shape of a host as a comment, and a module `base` whose
//! part `state-version` states the release each class's first host is installed with. Starting a
//! locket makes the key where there is none ([`key::ensure`]). In a chain, `locket new NAME` adds
//! `chain/NAME.toml`; `locket new chain` makes the one locket here a chain, its file moved to
//! `chain/<name>.toml` with its name taken out, for a chain's file is named by its stem.
//!
//! The app is a `world.wit` that imports `wasi:config/store` and exports `wasi:http/handler`, a
//! `component.toml` with the setting `greeting`, a crate whose `src/lib.rs` answers each request
//! with that setting and which depends on the crate `locket` from locket's repository, the WIT of
//! WASI's and locket's packages in `deps/`, taken from the release, and a flake whose
//! `packages.<platform>.default` holds its `component.wasm`, built `--locked`, and whose
//! `devShells.<platform>.default` holds cargo for wasm32-wasip3, whose first build writes the
//! `Cargo.lock`. A locket's `locket.toml` places it as `[apps.<name>]`, its flake the `source`.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use manifest::Files;
use schema::Name;

use crate::operator::Within;
use crate::release::Release;
use crate::{Exit, Machine, Refusal, key};

/// The word `locket new` takes to make the locket here a chain.
const CHAIN: &str = "chain";

/// The `flake.nix` of a locket.
const LOCKET_FLAKE: &str = r#"{
  inputs.locket.url = "github:something-in-reality/locket";

  outputs = inputs: inputs.locket.lib.outputs inputs;
}
"#;

/// The part of the module `base` that states the release each class's first host is installed
/// with.
const STATE_VERSION: &str = r#"{
  nixos.system.stateVersion = "26.11";
  darwin.system.stateVersion = 6;
}
"#;

/// Returns a locket's file: `[locket]`, with `name` where given, and the shape of a host as a
/// comment.
fn template(name: Option<&Name>) -> String {
    let name = name
        .map(|name| format!("name = \"{name}\"\n"))
        .unwrap_or_default();
    format!(
        "[locket]\n{name}# relay = \"relay.example.org\"\n\n\
         # [hosts.server]\n# platform = \"x86_64-linux\"\n\
         # roles    = [\"log\", \"object\", \"builder\", \"edge\"]\n\
         # modules  = [\"base\"]\n# users    = [\"alice\"]\n"
    )
}

/// What `locket new` changes, decided from the locket's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum New {
    /// Writes a locket of the name.
    Single(Name),
    /// Writes `chain/<name>.toml`.
    Chained(Name),
    /// Moves the one locket's `locket.toml` into `chain/`.
    Chain,
}

/// Why `locket new` writes nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Unwritten {
    /// The directory holds one locket, and a name other than `chain` is given.
    #[error("the directory holds a single locket: make it a chain first with `locket new chain`")]
    Single,
    /// The directory holds a chain already, and `chain` is given.
    #[error("the directory is a chain already")]
    Chained,
    /// The directory holds a chain, and no name is given.
    #[error("missing name of the new locket of the chain")]
    Unnamed,
    /// The directory holds no locket, and `chain` is given.
    #[error("no locket here to make a chain of: start one with `locket new`")]
    Empty,
    /// The directory's name is no locket's, and no name is given.
    #[error("invalid locket name `{0}`")]
    Invalid(String),
}

/// Returns what `locket new [name]` does in the directory `directory`: where it holds no locket,
/// starts one named `name` or after the directory; in a chain, adds `name`; given `chain` where
/// it holds one locket, makes it a chain.
///
/// # Errors
///
/// Returns the [`Unwritten`] of each case it refuses.
pub(crate) fn decide(directory: &Path, name: Option<Name>) -> Result<New, Unwritten> {
    let chain = name.as_ref().is_some_and(|name| name.as_str() == CHAIN);
    let single = directory.join(Files::LOCKET).is_file();
    let chained = directory.join(Files::CHAIN).is_dir();
    match (single, chained, name) {
        (true, _, _) if chain => Ok(New::Chain),
        (true, _, _) => Err(Unwritten::Single),
        (false, true, _) if chain => Err(Unwritten::Chained),
        (false, true, Some(name)) => Ok(New::Chained(name)),
        (false, true, None) => Err(Unwritten::Unnamed),
        (false, false, _) if chain => Err(Unwritten::Empty),
        (false, false, Some(name)) => Ok(New::Single(name)),
        (false, false, None) => {
            let file = directory.file_name().unwrap_or_default().to_string_lossy();
            file.parse()
                .map(New::Single)
                .map_err(|_| Unwritten::Invalid(file.into_owned()))
        }
    }
}

/// Does what `locket new [name]` does in the directory `within` names ([`decide`]), makes the key
/// of `machine` where there is none for a locket started, and writes what was done to its
/// terminal.
///
/// # Errors
///
/// Returns the [`Unwritten`] of a case [`decide`] refuses, and the errors of [`make`].
pub(crate) async fn locket(machine: &Machine, within: &Within, name: Option<Name>) -> Result<Exit> {
    let directory = &within.directory()?;
    let new = decide(directory, name)?;
    let done = make(directory, &new, machine).await?;
    writeln!(machine.terminal.err(), "{done}")?;
    Ok(Exit::Converged)
}

/// Does what `new` is in the locket's directory `directory`, and makes the key where there is
/// none for a locket started; returns what a person reads of it. Nix on `machine` reads the name
/// of the locket made a chain.
///
/// # Errors
///
/// Returns an error where a file is there already, or does not read, write or move, and
/// [`Refusal::Nix`] where nix does not read the locket made a chain.
async fn make(directory: &Path, new: &New, machine: &Machine) -> Result<String> {
    match new {
        New::Single(name) => {
            write(&directory.join(Files::LOCKET), &template(Some(name)))?;
            write(&directory.join("flake.nix"), LOCKET_FLAKE)?;
            let part = directory.join("modules/base/state-version/default.nix");
            write(&part, STATE_VERSION)?;
            key::ensure(machine)?;
            Ok(format!("wrote the locket `{name}`"))
        }
        New::Chained(name) => {
            let file = format!("{}/{name}.toml", Files::CHAIN);
            write(&directory.join(&file), &template(None))?;
            key::ensure(machine)?;
            Ok(format!("wrote {file} for the locket `{name}`"))
        }
        New::Chain => {
            let from = directory.join(Files::LOCKET);
            let text = std::fs::read_to_string(&from)
                .with_context(|| format!("failed to read `{}`", from.display()))?;
            let lockets = machine
                .nix()
                .lockets(directory)
                .await
                .map_err(Refusal::Nix)?;
            let files = Files::parse(&lockets, [], []).map_err(Refusal::Manifest)?;
            let name = files.locket(None).map_err(Refusal::Manifest)?.name.clone();
            let file = format!("{}/{name}.toml", Files::CHAIN);
            write(&directory.join(&file), &unnamed(&text))?;
            std::fs::remove_file(&from)
                .with_context(|| format!("failed to remove `{}`", from.display()))?;
            Ok(format!("moved {} to {file}", Files::LOCKET))
        }
    }
}

/// Returns the text of `locket.toml` with the key `name` of its table `[locket]` taken out.
fn unnamed(text: &str) -> String {
    let mut table = String::new();
    let mut kept = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            table = trimmed.to_owned();
        }
        let key = trimmed.split('=').next().unwrap_or_default().trim();
        if table == "[locket]" && trimmed.contains('=') && key == "name" {
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

/// Writes `contents` to the new file at `path`, making the directories above it.
///
/// # Errors
///
/// Returns an error where a file is at `path`, or it does not write.
fn write(path: &Path, contents: &str) -> Result<()> {
    if path.exists() {
        bail!("`{}` exists already", path.display());
    }
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create `{}`", parent.display()))?;
    std::fs::write(path, contents).with_context(|| format!("failed to write `{}`", path.display()))
}

/// The `Cargo.toml` of an app, with `{name}` for its name.
const CARGO: &str = r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
bytes = "1"
http = "1"
http-body-util = "0.1"
# What a component is written against: `Topic`, `Container`, `setting`.
locket = { git = "https://github.com/something-in-reality/locket" }
wasip3 = { version = "0.11", features = ["http-compat"] }
wit-bindgen = { version = "0.64", default-features = false, features = ["async", "async-spawn", "macros", "realloc", "std"] }
"#;

/// The `world.wit` of an app, with `{name}` for its name.
const WORLD: &str = r#"package app:{name};

/// Answers each request for its hostnames with its greeting.
world {name} {
    import wasi:config/store@0.2.0-rc.1;

    export wasi:http/handler@0.3.2;
}
"#;

/// The `component.toml` of an app.
const COMPONENT: &str = r#"memory = "64 MiB"

[settings]
greeting = "hello"
"#;

/// The `src/lib.rs` of an app, with `{name}` for its name.
const LIB: &str = r#"//! `{name}`: answers each request for its hostnames with its greeting, the setting `greeting`.

use bindings::exports::wasi::http::handler::Guest;
use bytes::Bytes;
use http_body_util::Full;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

/// The component: it exports `wasi:http/handler`.
struct App;

impl Guest for App {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let greeting: String = locket::setting("greeting")
            .map_err(|error| ErrorCode::InternalError(Some(error.to_string())))?;
        let body = answer(&greeting, request.uri().path());
        http_into_wasi_response(http::Response::new(Full::new(Bytes::from(body))))
    }
}

/// Returns the answer `greeting` gives a request for `path`.
fn answer(greeting: &str, path: &str) -> String {
    format!("{greeting} from {path}\n")
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`App`].
mod bindings {
    use super::App;

    wit_bindgen::generate!({
        path: ".",
        world: "app:{name}/{name}",
        with: {
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
        },
    });

    export!(App with_types_in self);
}

"#;

/// The `flake.nix` of an app, with `{name}` for its name and `{file}` for the name of the
/// WebAssembly its release build writes.
const FLAKE: &str = r#"{
  description = "{name}: a locket app";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      nixpkgs,
      rust-overlay,
      crane,
      ...
    }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "aarch64-linux"
        "x86_64-linux"
        "aarch64-darwin"
      ];
      # `f` of each system's packages, its toolchain with the target wasm32-wasip3, and crane on
      # that toolchain.
      each =
        f:
        lib.genAttrs systems (
          system:
          let
            pkgs = nixpkgs.legacyPackages.${system};
            toolchain = (rust-overlay.lib.mkRustBin { } pkgs).stable.latest.minimal.override {
              targets = [ "wasm32-wasip3" ];
            };
          in
          f {
            inherit pkgs toolchain;
            craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;
          }
        );
    in
    {
      # cargo and rustc for wasm32-wasip3: `cargo build --target wasm32-wasip3` writes the
      # `Cargo.lock` the package is built by.
      devShells = each (
        { pkgs, toolchain, ... }:
        {
          default = pkgs.mkShell { packages = [ toolchain ]; };
        }
      );

      # `component.wasm`: the crate built for wasm32-wasip3 in release.
      packages = each (
        { craneLib, ... }:
        let
          args = {
            pname = "{name}";
            version = "0.1.0";
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                (craneLib.fileset.commonCargoSources ./.)
                ./world.wit
                ./deps
              ];
            };
            strictDeps = true;
            cargoExtraArgs = "--locked --target wasm32-wasip3";
            doCheck = false;
          };
        in
        {
          default = craneLib.mkCargoDerivation (
            args
            // {
              cargoArtifacts = craneLib.buildDepsOnly args;
              buildPhaseCargoCommand = "cargoWithProfile build --locked --target wasm32-wasip3";
              doInstallCargoArtifacts = false;
              installPhaseCommand = ''
                install -D -m 0444 target/wasm32-wasip3/release/{file}.wasm $out/component.wasm
              '';
            }
          );
        }
      );
    };
}
"#;

/// Writes the app `name` in the new directory `name` of the working directory of `machine`, with
/// the WIT of WASI's and locket's packages from its release, and writes what was done to its
/// terminal.
///
/// # Errors
///
/// Returns an error where `name` is no WIT identifier, the directory exists, or a file does not
/// read or write.
pub(crate) fn app(machine: &Machine, name: &Name) -> Result<Exit> {
    let app = machine.working.join(name.as_str());
    let mut files = files(name)?;
    files.extend(
        packages(&machine.release.clone()?)?
            .into_iter()
            .map(|(file, text)| (format!("deps/{file}"), text)),
    );
    std::fs::create_dir(&app).with_context(|| format!("failed to create `{}`", app.display()))?;
    for (path, contents) in files {
        let path = app.join(path);
        let parent = path.parent().unwrap_or(&app);
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create `{}`", parent.display()))?;
        std::fs::write(&path, contents)
            .with_context(|| format!("failed to write `{}`", path.display()))?;
    }
    writeln!(machine.terminal.err(), "wrote the app `{name}` in {name}/")?;
    Ok(Exit::Converged)
}

/// Returns each file of the app `name`, by its path in the app.
fn files(name: &Name) -> Result<Vec<(String, String)>> {
    let name = name.as_str();
    ensure!(
        name.split('-')
            .all(|word| word.starts_with(|c: char| c.is_ascii_lowercase())),
        "`{name}` is no WIT identifier: each word of it starts with a letter"
    );
    let fill = |template: &str| {
        template
            .replace("{name}", name)
            .replace("{file}", &name.replace('-', "_"))
    };
    Ok(vec![
        ("Cargo.toml".into(), fill(CARGO)),
        ("world.wit".into(), fill(WORLD)),
        (manifest::Component::FILE.into(), COMPONENT.into()),
        ("src/lib.rs".into(), fill(LIB)),
        ("flake.nix".into(), fill(FLAKE)),
    ])
}

/// Returns each file of WASI's and locket's packages the release's components resolve against,
/// by its path under `deps/`: each `deps/*.wit`, and each `*.wit` of a directory of `deps/`, whose
/// package is of `wasi:` or `locket:`.
fn packages(release: &Release) -> Result<BTreeMap<String, String>> {
    let mut packages = BTreeMap::new();
    let components = std::fs::read_dir(&release.components)
        .with_context(|| format!("failed to read `{}`", release.components.display()))?;
    for component in components {
        let Ok(deps) = std::fs::read_dir(component?.path().join("deps")) else {
            continue;
        };
        for entry in deps {
            let package = package(&entry?.path())?;
            let ours = package.iter().any(|(_, text)| {
                text.lines().any(|line| {
                    line.starts_with("package wasi:") || line.starts_with("package locket:")
                })
            });
            if ours {
                for (name, text) in package {
                    packages.entry(name).or_insert(text);
                }
            }
        }
    }
    Ok(packages)
}

/// Returns each WIT file of the package at `path` of `deps/`, by its path under `deps/`: the
/// file itself, or each `*.wit` of the directory.
fn package(path: &Path) -> Result<Vec<(String, String)>> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let files: Vec<(String, PathBuf)> = if path.is_dir() {
        let entries = std::fs::read_dir(path)
            .with_context(|| format!("failed to read `{}`", path.display()))?;
        let mut files = Vec::new();
        for entry in entries {
            let file = entry?.path();
            let named = file
                .file_name()
                .map(|file| file.to_string_lossy().into_owned());
            if let Some(named) = named.filter(|named| named.ends_with(".wit")) {
                files.push((format!("{name}/{named}"), file));
            }
        }
        files
    } else if name.ends_with(".wit") {
        vec![(name, path.to_owned())]
    } else {
        Vec::new()
    };
    files
        .into_iter()
        .map(|(name, file)| {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("failed to read `{}`", file.display()))?;
            Ok((name, text))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use manifest::Files;
    use schema::Name;

    use super::{New, Unwritten, decide};

    #[test]
    fn new_writes_a_locket_a_chain_member_or_a_chain() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let [empty, single, chained, unnamed] =
            ["home", "single", "chained", "Not A Name"].map(|name| directory.path().join(name));
        for made in [&empty, &single, &chained.join(Files::CHAIN), &unnamed] {
            std::fs::create_dir_all(made).expect("a directory");
        }
        std::fs::write(single.join(Files::LOCKET), "").expect("a locket's file");
        let [home, web, chain] = ["home", "web", "chain"].map(Name::from_static);
        let decided = [
            decide(&empty, None),
            decide(&empty, Some(web.clone())),
            decide(&empty, Some(chain.clone())),
            decide(&single, Some(chain.clone())),
            decide(&single, Some(web.clone())),
            decide(&chained, Some(web.clone())),
            decide(&chained, None),
            decide(&chained, Some(chain)),
            decide(&unnamed, None),
        ];
        let expected = [
            Ok(New::Single(home)),
            Ok(New::Single(web.clone())),
            Err(Unwritten::Empty),
            Ok(New::Chain),
            Err(Unwritten::Single),
            Ok(New::Chained(web)),
            Err(Unwritten::Unnamed),
            Err(Unwritten::Chained),
            Err(Unwritten::Invalid("Not A Name".into())),
        ];
        assert_eq!(decided, expected);
    }
}
