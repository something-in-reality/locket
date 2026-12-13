//! `locket new [NAME]` writes a locket's directory in the current directory, and
//! `locket new app <name>` creates an app, a component in its own repository, in a new directory
//! with that name.
//!
//! A locket's directory contains a standard flake whose outputs are computed by locket's library
//! function, a `locket.toml` with the locket's name and an example host and app as comments, and a
//! module `base` whose part `state-version` specifies the release that each class's first host is
//! installed with. Starting a locket creates the key if none exists ([`key::ensure`]). In a
//! chain, `locket new NAME` adds `chain/NAME.toml`. `locket new chain` converts the single locket
//! in the directory into a chain: its file is moved to `chain/<name>.toml` with the name removed,
//! because a chain's file is named by its stem.
//!
//! An app consists of:
//! - a `world.wit` that imports `wasi:config/store` and exports `wasi:http/handler`;
//! - a `component.toml` with the setting `greeting`;
//! - a crate whose `src/lib.rs` responds to each request with that setting, and which depends on
//!   the crate `locket` from locket's repository;
//! - the WIT of the WASI and locket packages in `deps/`, copied from the release;
//! - a flake whose outputs are computed by locket's `lib.app`: `packages.<platform>.default`, the
//!   component built with `--locked` like the release's components, and
//!   `devShells.<platform>.default`, cargo for wasm32-wasip3, whose first build writes the
//!   `Cargo.lock`.
//!
//! A locket adds the app as two entries: the input `<name>` of its `flake.nix`, whose
//! `flake.lock` pins the app's revision, and the table `[apps.<name>]` of its file, which places
//! the app. `locket update` moves the input to the newest revision.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use manifest::Files;
use schema::Name;

use crate::line::Line;
use crate::operator::Within;
use crate::release::Release;
use crate::{Exit, Machine, Refusal, key};

/// The argument to `locket new` that converts the locket in the directory into a chain.
const CHAIN: &str = "chain";

/// The `flake.nix` of a locket.
const LOCKET_FLAKE: &str = r#"{
  inputs.locket.url = "github:something-in-reality/locket";
  # An app is the input of the same name, placed by its table `[apps.<name>]`.
  # inputs.site.url = "github:alice/site";

  outputs = inputs: inputs.locket.lib.outputs inputs;
}
"#;

/// The part of the module `base` that specifies the release each class's first host is
/// installed with: the state version of each class, taken from the nixpkgs and nix-darwin that
/// locket is built with.
const STATE_VERSION: &str = concat!(
    "{\n  nixos.system.stateVersion = \"",
    env!("LOCKET_NIXOS_STATE_VERSION"),
    "\";\n  darwin.system.stateVersion = ",
    env!("LOCKET_DARWIN_STATE_VERSION"),
    ";\n}\n",
);

/// Returns a locket's file: `[locket]`, with `name` if given, and an example host and app as
/// comments.
fn template(name: Option<&Name>) -> String {
    let name = name
        .map(|name| format!("name = \"{name}\"\n"))
        .unwrap_or_default();
    format!(
        "[locket]\n{name}# relay = \"relay.example.org\"\n\n\
         # [hosts.server]\n# platform = \"x86_64-linux\"\n\
         # roles    = [\"log\", \"object\", \"builder\", \"edge\"]\n\
         # modules  = [\"base\"]\n# users    = [\"alice\"]\n\n\
         # [apps.site]\n# hosts     = [\"server\"]\n# hostnames = [\"example.org\"]\n"
    )
}

/// The change `locket new` applies, decided from the locket's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum New {
    /// Writes a locket with the given name.
    Single(Name),
    /// Writes `chain/<name>.toml`.
    Chained(Name),
    /// Moves the single locket's `locket.toml` into `chain/`.
    Chain,
}

/// The reason `locket new` writes nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Unwritten {
    /// The directory contains a single locket, and a name other than `chain` is given.
    #[error("directory already holds a locket; run `locket new chain` to convert it to a chain")]
    Single,
    /// The directory already contains a chain, and `chain` is given.
    #[error("directory is already a chain")]
    Chained,
    /// The directory contains a chain, and no name is given.
    #[error("missing name for the new locket in the chain")]
    Unnamed,
    /// The directory contains no locket, and `chain` is given.
    #[error("no locket in this directory to convert; run `locket new` to create one")]
    Empty,
    /// The directory's name is not a valid locket name, and no name is given.
    #[error("invalid locket name `{0}`")]
    Invalid(String),
}

/// Returns the change `locket new [name]` applies in `directory`. If the directory contains no
/// locket, it starts one named `name`, or named after the directory. In a chain, it adds `name`.
/// If the directory contains a single locket and `name` is `chain`, it converts it into a chain.
///
/// # Errors
///
/// Returns the matching [`Unwritten`] for each case it rejects.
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

/// Runs `locket new [name]` in the directory named by `within` ([`decide`]), creates the key of
/// `machine` for a new locket if none exists, and writes the result to the terminal.
///
/// # Errors
///
/// Returns the [`Unwritten`] of a case that [`decide`] rejects, and the errors of [`make`].
pub(crate) async fn locket(machine: &Machine, within: &Within, name: Option<Name>) -> Result<Exit> {
    let directory = &within.directory()?;
    let new = decide(directory, name)?;
    let line = make(directory, &new, machine).await?;
    writeln!(machine.terminal.err(), "{line}")?;
    Ok(Exit::Converged)
}

/// Applies `new` in the locket's directory `directory`, and creates the key for a new locket if
/// none exists. Returns the line shown to the person. When converting a locket into a chain, nix
/// on `machine` reads the locket's name.
///
/// # Errors
///
/// Returns an error if a file already exists or cannot be read, written or moved, and
/// [`Refusal::Nix`] if nix fails to read the locket being converted into a chain.
async fn make(directory: &Path, new: &New, machine: &Machine) -> Result<Line> {
    match new {
        New::Single(name) => {
            write(&directory.join(Files::LOCKET), &template(Some(name)))?;
            write(&directory.join("flake.nix"), LOCKET_FLAKE)?;
            let part = directory.join("modules/base/state-version/default.nix");
            write(&part, STATE_VERSION)?;
            key::ensure(machine)?;
            Ok(Line::status("Created", format!("locket {name}")))
        }
        New::Chained(name) => {
            let file = format!("{}/{name}.toml", Files::CHAIN);
            write(&directory.join(&file), &template(None))?;
            key::ensure(machine)?;
            Ok(Line::status("Created", format!("locket {name} in {file}")))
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
            Ok(Line::status(
                "Moved",
                format!("{} to {file}", Files::LOCKET),
            ))
        }
    }
}

/// Returns the text of `locket.toml` with the key `name` removed from its table `[locket]`.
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

/// Writes `contents` to a new file at `path`, creating its parent directories.
///
/// # Errors
///
/// Returns an error if a file already exists at `path`, or if writing fails.
fn write(path: &Path, contents: &str) -> Result<()> {
    if path.exists() {
        bail!("`{}` already exists", path.display());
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

/// The `flake.nix` of an app.
const FLAKE: &str = r#"{
  inputs.locket.url = "github:something-in-reality/locket";

  outputs = inputs: inputs.locket.lib.app inputs;
}
"#;

/// Writes the app `name` into a new directory `name` in `machine`'s working directory, with the
/// WIT of the WASI and locket packages from its release, and writes the result to the terminal.
///
/// # Errors
///
/// Returns an error if `name` is not a WIT identifier, the directory exists, or a file cannot be
/// read or written.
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
    let line = Line::status("Created", format!("app {name} in {name}/"));
    writeln!(machine.terminal.err(), "{line}")?;
    let added =
        format!("a locket adds the app as the input `{name}` and the table `[apps.{name}]`");
    writeln!(machine.terminal.err(), "{}", Line::note(added))?;
    Ok(Exit::Converged)
}

/// Returns each file of the app `name`, keyed by its path in the app.
fn files(name: &Name) -> Result<Vec<(String, String)>> {
    let name = name.as_str();
    ensure!(
        name.split('-')
            .all(|word| word.starts_with(|c: char| c.is_ascii_lowercase())),
        "invalid app name `{name}`: each word must start with a lowercase letter"
    );
    let fill = |template: &str| template.replace("{name}", name);
    Ok(vec![
        ("Cargo.toml".into(), fill(CARGO)),
        ("world.wit".into(), fill(WORLD)),
        (manifest::Component::FILE.into(), COMPONENT.into()),
        ("src/lib.rs".into(), fill(LIB)),
        ("flake.nix".into(), FLAKE.into()),
    ])
}

/// Returns each file of the WASI and locket packages that the release's components resolve
/// against, keyed by its path under `deps/`. These are each `deps/*.wit`, and each `*.wit` in a
/// directory of `deps/`, whose package is in `wasi:` or `locket:`.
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

/// Returns each WIT file of the package at `path` in `deps/`, keyed by its path under `deps/`:
/// the file itself, or each `*.wit` in the directory.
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
