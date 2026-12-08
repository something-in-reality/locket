//! `locket new app <name>`: an app, a component in a repository of its own, in a new directory of
//! its name.
//!
//! The app is a `world.wit` that exports `wasi:http/handler`, a `component.toml`, a crate whose
//! `src/lib.rs` answers each request with a greeting and whose `Cargo.lock` is the one its
//! `Cargo.toml` resolves to, the WIT of WASI's and locket's packages in `deps/`, taken from the
//! release, and a flake. The flake's output `components.<name>` is the directory of its world,
//! `deps/` and `component.toml`; `packages.<platform>.<name>` holds its `component.wasm`, built
//! `--locked`. A locket's `locket.toml` places it with the flake as a component's `source`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use locket::Name;

use crate::release::Release;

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
wasip3 = { version = "0.11", features = ["http-compat"] }
wit-bindgen = { version = "0.64", default-features = false, features = ["async", "async-spawn", "macros", "realloc", "std"] }
"#;

/// The `Cargo.lock` of an app, with `{name}` for its name: the versions [`CARGO`] resolves to.
const LOCK: &str = include_str!("app.lock");

/// The `world.wit` of an app, with `{name}` for its name.
const WORLD: &str = r#"package app:{name};

/// Answers each request for its names.
world {name} {
    export wasi:http/handler@0.3.2;
}
"#;

/// The `component.toml` of an app.
const COMPONENT: &str = r#"memory = "64 MiB"
"#;

/// The `src/lib.rs` of an app, with `{name}` for its name.
const LIB: &str = r#"//! `{name}`: answers each request for its names with a greeting.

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
        let body = greeting(request.uri().path());
        http_into_wasi_response(http::Response::new(Full::new(Bytes::from(body))))
    }
}

/// Returns the greeting of a request for `path`.
fn greeting(path: &str) -> String {
    format!("hello from {path}\n")
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`App`].
mod bindings {
    use super::App;

    wit_bindgen::generate!({
        path: ".",
        world: "app:{name}/{name}",
        with: {
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
        },
    });

    export!(App with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_greeting_names_the_path() {
        assert_eq!(greeting("/"), "hello from /\n");
    }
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
    in
    {
      # The app's world, the WIT it resolves against, and what it requires.
      components.{name} = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions [
          ./world.wit
          ./deps
          ./component.toml
        ];
      };

      # `component.wasm`: the crate built for wasm32-wasip3 in release.
      packages = lib.genAttrs systems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          toolchain = (rust-overlay.lib.mkRustBin { } pkgs).stable.latest.minimal.override {
            targets = [ "wasm32-wasip3" ];
          };
          craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;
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
          {name} = craneLib.mkCargoDerivation (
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

/// Writes the app `name` in the new directory `name` of `directory`, with the WIT of WASI's and
/// locket's packages from `release`.
///
/// # Errors
///
/// Returns an error where `name` is no WIT identifier, the directory exists, or a file does not
/// read or write.
pub fn app(directory: &Path, name: &Name, release: &Release) -> Result<()> {
    let app = directory.join(name.as_str());
    let mut files = files(name)?;
    files.extend(
        packages(release)?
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
    Ok(())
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
        ("Cargo.lock".into(), fill(LOCK)),
        ("world.wit".into(), fill(WORLD)),
        (manifest::Requirements::FILE.into(), COMPONENT.into()),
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
    use expect_test::expect;

    use super::*;

    // The world and the flake name the app throughout; the flake names the file the build
    // writes, with underscores for hyphens.
    #[test]
    fn files_name_the_app_throughout() {
        let name: Name = "hello-world".parse().expect("a name");
        let files = files(&name).expect("the files");
        let file = |path: &str| &files.iter().find(|(at, _)| at == path).expect("the file").1;
        assert!(file("Cargo.toml").contains("name = \"hello-world\""));
        assert!(file("Cargo.lock").contains("name = \"hello-world\""));
        expect![[r#"
            package app:hello-world;

            /// Answers each request for its names.
            world hello-world {
                export wasi:http/handler@0.3.2;
            }
        "#]]
        .assert_eq(file("world.wit"));
        assert!(file("src/lib.rs").contains("world: \"app:hello-world/hello-world\""));
        assert!(file("flake.nix").contains("release/hello_world.wasm $out/component.wasm"));
        assert!(file("flake.nix").contains("components.hello-world = "));
    }

    // The lock is the one cargo resolves for the app's `Cargo.toml`, so the flake's `--locked`
    // build takes it as it is.
    #[test]
    fn the_lock_is_the_one_cargo_resolves_for_the_app() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let name: Name = "hello-world".parse().expect("a name");
        for (path, contents) in files(&name).expect("the files") {
            let path = directory.path().join(path);
            std::fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
            std::fs::write(path, contents).expect("the file");
        }
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let manifest = directory.path().join("Cargo.toml");
        let metadata = std::process::Command::new(cargo)
            .args(["metadata", "--locked", "--offline", "--format-version", "1"])
            .arg("--manifest-path")
            .arg(&manifest)
            .output()
            .expect("cargo runs");
        let stderr = String::from_utf8_lossy(&metadata.stderr);
        assert!(metadata.status.success(), "{stderr}");
    }

    // A name with a word that starts with a digit is no WIT identifier.
    #[test]
    fn a_word_starting_with_a_digit_is_refused() {
        let name: Name = "app-2x".parse().expect("a name");
        let refused = files(&name).expect_err("no WIT identifier");
        assert_eq!(
            refused.to_string(),
            "`app-2x` is no WIT identifier: each word of it starts with a letter"
        );
    }
}
