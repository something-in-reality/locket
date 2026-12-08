//! The operator's kernel: what the commands send through ([`Operator`]), the components it runs
//! of its own ([`Own`]), and how it starts.
//!
//! An operator's kernel runs `deploy` and a `blob` of its own, from the components this build
//! of `locket` ships ([`Shipped`]). It routes by a declaration [`Own::over`] makes: the locket's,
//! with `blob` in the operator. Everything `deploy` adds is then in the operator's `blob`, which
//! also serves a host the operator hands a declaration.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::{Locket, SecretKey, Seed};
use kernel::wire::Iroh;
use kernel::{Builder, Directories, Kernel};
use locket::declaration::{Component, Declaration, Grants, Host, Hosts, Mode, Setting, Source};
use locket::kernel::{self as status, State, Status};
use locket::{Blob, Client, Hash, Request};
use manifest::Manifest;
use tempfile::TempDir;

/// The component that evaluates and publishes the declaration.
pub(crate) const DEPLOY: &str = "deploy";

/// The component that keeps content by hash.
pub(crate) const BLOB: &str = "blob";

/// The media type of a component's WebAssembly.
const WASM: &str = "application/wasm";

/// How long a host's kernel or `log` is waited for before it is taken as silent.
pub(crate) const ASK: Duration = Duration::from_secs(10);

/// What a command sends through: an operator's kernel.
#[allow(async_fn_in_trait, reason = "a command's futures stay on its task")]
pub(crate) trait Operator: Client {
    /// Applies `declaration`: routes by it, and runs each component it places in the operator.
    fn declare(&self, declaration: Declaration);

    /// Sends `request` to the component `component` on the kernel of `host`, or where the
    /// declaration runs it.
    async fn send_to<R: Request>(
        &self,
        component: &str,
        host: Option<&str>,
        request: &R,
    ) -> locket::Result<R::Response>;
}

impl Operator for Kernel {
    fn declare(&self, declaration: Declaration) {
        Kernel::declare(self, declaration);
    }

    async fn send_to<R: Request>(
        &self,
        component: &str,
        host: Option<&str>,
        request: &R,
    ) -> locket::Result<R::Response> {
        Kernel::send_to(self, component, host, request).await
    }
}

/// A started operator's kernel, and the cache directory it holds while it runs.
#[derive(Debug)]
pub(crate) struct Started {
    /// The kernel.
    pub(crate) kernel: Kernel,
    _cache: TempDir,
}

/// Starts the kernel of the locket `locket`, its components' state under `state` or else in its
/// temporary cache, holding `wasm` as the WebAssembly of the components it runs.
///
/// # Errors
///
/// Returns an error where the cache directory, the key of its endpoint or the endpoint is not
/// made.
pub(crate) async fn start(
    locket: Seed<Locket>,
    state: Option<PathBuf>,
    wasm: Vec<Vec<u8>>,
) -> Result<Started> {
    let cache = tempfile::tempdir().context("failed to make the cache directory")?;
    let mut key = [0; 32];
    getrandom::fill(&mut key).context("failed to make the endpoint's key")?;
    let wire = Iroh::bind(SecretKey::from_bytes(&key))
        .await
        .context("failed to bind the endpoint")?;
    let directories = Directories {
        root: "/".into(),
        state: state.unwrap_or_else(|| cache.path().join("state")),
        cache: cache.path().to_owned(),
    };
    let builder = Kernel::operator(locket, wire, directories);
    let kernel = wasm.into_iter().fold(builder, Builder::wasm).start();
    Ok(Started {
        kernel,
        _cache: cache,
    })
}

/// Returns the directory of the operator's state for the locket `locket`:
/// `$XDG_STATE_HOME/locket/<locket>`, or `~/.local/state/locket/<locket>`.
///
/// # Errors
///
/// Returns an error where neither `$XDG_STATE_HOME` nor the home directory is known.
pub(crate) fn state(locket: &str) -> Result<PathBuf> {
    let home = match std::env::var_os("XDG_STATE_HOME") {
        Some(home) => PathBuf::from(home),
        None => std::env::home_dir()
            .context("no home directory")?
            .join(".local/state"),
    };
    Ok(home.join("locket").join(locket))
}

/// Reads `locket.toml` in the locket's directory `directory`.
///
/// # Errors
///
/// Returns an error where the file does not read or is no `locket.toml`.
pub(crate) fn manifest(directory: &Path) -> Result<Manifest> {
    let path = directory.join(Manifest::FILE);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read `{}`", path.display()))?;
    Ok(Manifest::parse(&text)?)
}

/// The components this build of `locket` ships: `<name>/component.wasm` beside
/// `<name>/world.wit`, in the directory `LOCKET_COMPONENTS` named at build time.
#[derive(Debug, Clone)]
pub(crate) struct Shipped(PathBuf);

impl Shipped {
    /// Returns the components this build ships.
    ///
    /// # Errors
    ///
    /// Returns an error where the build names no directory of components.
    pub(crate) fn new() -> Result<Shipped> {
        match option_env!("LOCKET_COMPONENTS") {
            Some(directory) if !directory.is_empty() => Ok(Shipped(directory.into())),
            _ => bail!("this build of `locket` holds no components"),
        }
    }

    /// Returns the directory of the components.
    pub(crate) fn directory(&self) -> &Path {
        &self.0
    }

    /// Returns the statement of the shipped component `name` on `hosts`, with `settings` and
    /// `grants`, and its WebAssembly.
    ///
    /// # Errors
    ///
    /// Returns an error where its files do not read, or its world does not parse.
    pub(crate) fn component(
        &self,
        name: &str,
        hosts: Hosts,
        settings: BTreeMap<String, Setting>,
        grants: Grants,
    ) -> Result<(Component, Vec<u8>)> {
        let directory = self.0.join(name);
        let wasm = std::fs::read(directory.join("component.wasm"))
            .with_context(|| format!("failed to read the WebAssembly of `{name}`"))?;
        let world = std::fs::read_to_string(directory.join("world.wit"))
            .with_context(|| format!("failed to read the world of `{name}`"))?;
        let world = world::World::parse(&world)
            .with_context(|| format!("invalid world of `{name}`"))?;
        let component = Component {
            source: Source::Blob(Blob {
                hash: Hash::of(&wasm),
                size: wasm.len() as u64,
                media_type: WASM.to_owned(),
            }),
            world: world.lines,
            hosts,
            names: Vec::new(),
            access: Vec::new(),
            settings,
            grants,
            memory: manifest::MEMORY,
        };
        Ok((component, wasm))
    }
}

/// The components an operator's kernel runs of its own: `deploy`, and `blob`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Own(BTreeMap<String, Component>);

impl Own {
    /// Returns the operator's components, for the locket's directory `directory` and the key's
    /// file `key`, each absolute, and their WebAssembly.
    ///
    /// `deploy` reads the paths its settings name, each granted to it, and runs `nix` and
    /// `nix-store`; `blob` keeps its store in its state.
    ///
    /// # Errors
    ///
    /// Returns an error where a path is not UTF-8, or a shipped component does not read.
    pub(crate) fn new(
        shipped: &Shipped,
        directory: &Path,
        key: &Path,
    ) -> Result<(Own, Vec<Vec<u8>>)> {
        let key_directory = key.parent().context("the key's file is in no directory")?;
        let mut paths = vec![
            ("directory", directory, directory),
            ("key", key, key_directory),
            ("components", shipped.directory(), shipped.directory()),
        ];
        if let Some(images) = option_env!("LOCKET_IMAGES").filter(|images| !images.is_empty()) {
            paths.push(("images", Path::new(images), Path::new(images)));
        }
        let mut settings = BTreeMap::new();
        let mut filesystem = BTreeMap::new();
        for (setting, path, granted) in paths {
            settings.insert(setting.to_owned(), Setting::Value(text(path)?));
            filesystem.insert(text(granted)?, Mode::Read);
        }
        let deploy = Grants {
            filesystem,
            proc: vec!["nix".to_owned(), "nix-store".to_owned()],
            ..Grants::default()
        };
        let blob = Grants {
            state: true,
            ..Grants::default()
        };
        let mut own = BTreeMap::new();
        let mut wasm = Vec::new();
        for (name, settings, grants) in [
            (DEPLOY, settings, deploy),
            (BLOB, BTreeMap::new(), blob),
        ] {
            let (component, bytes) = shipped.component(name, Hosts::Operator, settings, grants)?;
            own.insert(name.to_owned(), component);
            wasm.push(bytes);
        }
        Ok((Own(own), wasm))
    }

    /// Returns `base` with the operator's components in the operator, in place of any of their
    /// names it states.
    pub(crate) fn over(&self, base: &Declaration) -> Declaration {
        let mut declaration = base.clone();
        declaration.components.extend(self.0.clone());
        declaration
    }

    /// Returns the names of the operator's components.
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
}

/// Returns the text of `path`.
fn text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .with_context(|| format!("`{}` is not UTF-8", path.display()))
}

/// Returns the declaration of the locket `locket` that states nothing.
pub(crate) fn empty(locket: &str) -> Declaration {
    Declaration {
        locket: locket.to_owned(),
        hosts: BTreeMap::new(),
        components: BTreeMap::new(),
        issuers: Vec::new(),
    }
}

/// Returns `declaration` without the components it places in an operator: what an operator's
/// kernel routes by and runs nothing of.
pub(crate) fn hosted(declaration: &Declaration) -> Declaration {
    let mut hosted = declaration.clone();
    hosted
        .components
        .retain(|_, component| matches!(component.hosts, Hosts::Named(_)));
    hosted
}

/// Returns the declaration an operator routes by before it reads the locket's from `log`: each
/// host of `manifest` with the id `locket` derives for it, and each of locket's own components
/// it places on hosts, as shipped.
///
/// # Errors
///
/// Returns an error where a shipped component does not read.
pub(crate) fn routing(
    manifest: &Manifest,
    locket: &Seed<Locket>,
    shipped: &Shipped,
) -> Result<Declaration> {
    let mut declaration = empty(manifest.name.as_str());
    for (name, host) in &manifest.hosts {
        let host = Host {
            id: *locket.child(name).id().as_bytes(),
            platform: host.platform,
            system: None,
            machine: host.machine.clone(),
        };
        declaration.hosts.insert(name.to_string(), host);
    }
    for (name, component) in &manifest.components {
        if component.source.is_some() || component.hosts == Hosts::Operator {
            continue;
        }
        let hosts = component.hosts.clone();
        let (component, _) = shipped.component(name.as_str(), hosts, BTreeMap::new(), Grants::default())?;
        declaration.components.insert(name.to_string(), component);
    }
    Ok(declaration)
}

/// Waits until each of the operator's components `own` runs.
///
/// # Errors
///
/// Returns an error where one fails to load or traps, or the kernel does not answer.
pub(crate) async fn ready<O: Operator>(operator: &O, own: &Own) -> Result<()> {
    loop {
        let status::Response::Status(status) = operator
            .send_to(status::NAME, None, &status::Request::Status)
            .await?
        else {
            bail!("unexpected response of the kernel");
        };
        let mut waiting = false;
        for component in &status.components {
            if !own.names().any(|name| name == component.name) {
                continue;
            }
            match &component.state {
                State::Running => {}
                State::Waiting(_) => waiting = true,
                State::Restarting(reason) => bail!("`{}` does not run: {reason}", component.name),
            }
        }
        if !waiting {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns what the kernel of `host` runs, or `None` where it does not answer within [`ASK`].
pub(crate) async fn status<O: Operator>(operator: &O, host: &str) -> Option<Status> {
    let asked = operator.send_to(status::NAME, Some(host), &status::Request::Status);
    match tokio::time::timeout(ASK, asked).await {
        Ok(Ok(status::Response::Status(status))) => Some(status),
        _ => None,
    }
}
