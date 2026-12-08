//! `locket new component <name>`: a component's crate in a new directory of its name.
//!
//! The crate exports the package `<name>:<name>`, whose handler answers a request with a
//! greeting; its unit test calls the handler's logic natively. Its flake's default package
//! holds `component.wasm`, which a locket's `deploy` reads where `locket.toml` names the flake
//! as a component's `source`.

use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use identity::Name;

/// The `Cargo.toml` of a component, with `{name}` for its name and `{version}` for locket's.
const CARGO: &str = r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
locket = { git = "https://github.com/something-in-reality/locket", tag = "v{version}" }
postcard-schema = { version = "0.2.6", features = ["derive"] }
serde = { version = "1", features = ["derive"] }
"#;

/// The `world.wit` of a component, with `{name}` for its name.
const WORLD: &str = r#"package component:{name};

world {name} {
    export {name}:{name}/handler@1.0.0;
}
"#;

/// The `src/lib.rs` of a component, with `{name}` for its name.
const LIB: &str = r#"//! `{name}`: answers each request with a greeting.

use locket::{Principal, Schema};
use serde::{Deserialize, Serialize};

locket::component! {
    "{name}:{name}/handler" => handle,
}

/// A request of `{name}:{name}@1`: whom to greet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Request {
    /// Whom to greet.
    pub person: String,
}

impl locket::Request for Request {
    const PACKAGE: &'static str = "{name}:{name}@1";
    type Response = String;
}

/// Handles a request of `{name}:{name}@1`.
async fn handle(_principal: Principal, request: Request) -> locket::Result<String> {
    Ok(greeting(&request.person))
}

/// Returns the greeting of `person`.
fn greeting(person: &str) -> String {
    format!("hello, {person}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greets_by_name() {
        assert_eq!(greeting("alice"), "hello, alice");
    }
}
"#;

/// The `flake.nix` of a component, with `{name}` for its name and `{file}` for the name of the
/// WebAssembly its release build writes.
const FLAKE: &str = r#"{
  description = "{name}: a locket component";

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

/// Writes the crate of the component `name` in the new directory `name`.
///
/// # Errors
///
/// Returns an error where `name` is no WIT identifier, the directory exists, or a file does not
/// write.
pub(crate) fn component(name: &Name) -> Result<()> {
    let directory = Path::new(name.as_str());
    for (path, contents) in files(name)? {
        let path = directory.join(path);
        let parent = path.parent().unwrap_or(directory);
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create `{}`", parent.display()))?;
        let mut file = std::fs::File::create_new(&path)
            .with_context(|| format!("failed to create `{}`", path.display()))?;
        std::io::Write::write_all(&mut file, contents.as_bytes())
            .with_context(|| format!("failed to write `{}`", path.display()))?;
    }
    println!("created component `{name}` in {name}/");
    Ok(())
}

/// Returns each file of the crate of the component `name`, by its path in the crate.
fn files(name: &Name) -> Result<[(&'static str, String); 4]> {
    let name = name.as_str();
    ensure!(
        name.split('-').all(|word| word.starts_with(|c: char| c.is_ascii_lowercase())),
        "`{name}` is no WIT identifier: each word of it starts with a letter"
    );
    let fill = |template: &str| {
        template
            .replace("{name}", name)
            .replace("{version}", identity::VERSION)
            .replace("{file}", &name.replace('-', "_"))
    };
    Ok([
        ("Cargo.toml", fill(CARGO)),
        ("world.wit", fill(WORLD)),
        ("src/lib.rs", fill(LIB)),
        ("flake.nix", fill(FLAKE)),
    ])
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    // The world and the handler name the package `<name>:<name>`, and the flake the file the
    // build writes, with underscores for hyphens.
    #[test]
    fn files_name_the_component_throughout() {
        let name: Name = "hello-world".parse().expect("a name");
        let [cargo, world, lib, flake] = files(&name).expect("the files");
        assert!(cargo.1.contains("name = \"hello-world\""));
        expect![[r#"
            package component:hello-world;

            world hello-world {
                export hello-world:hello-world/handler@1.0.0;
            }
        "#]]
        .assert_eq(&world.1);
        assert!(lib.1.contains("\"hello-world:hello-world/handler\" => handle"));
        assert!(lib.1.contains("const PACKAGE: &'static str = \"hello-world:hello-world@1\";"));
        assert!(flake.1.contains("release/hello_world.wasm $out/component.wasm"));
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
