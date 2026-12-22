//! [`Nix`]: an in-memory nix, run by every host and by the command.
//!
//! It evaluates the locket's directory to what its [`Files`] evaluate to, the output of `#locket`
//! ([`Printed`], serialized in the form `manifest` reads). Each machine has a store of paths:
//! - an evaluation instantiates derivations in the store of the machine that evaluates;
//! - a build realises a derivation that is in the store;
//! - `nix store sign` signs the closure of a path, what it refers to ([`Nix::refer`]) with it;
//! - a copy adds paths from the store of another machine ([`serve`](crate::serve)), each once
//!   ([`Nix::copied`]);
//! - `nix build --out-link` links a root under the machine's roots;
//! - nothing is substituted.
//!
//! Each path in a store is realised under each root of the machine: a system's bootspec and
//! fstab, an app's `component.wasm`, a source's world, or an image's disk.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use manifest::{Locket, Printed, System};
use parking_lot::Mutex;
use schema::Name;
use schema::declaration::{Built, Declaration, Platform};
use schema::nix::{PublicKey, StorePath};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;

use crate::programs::Output;
use crate::serve::Info;

/// What a NixOS system boots, as its bootspec names it: a host restarts to switch to a system that
/// boots another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Boot {
    /// The path of its Linux image.
    pub kernel: String,
    /// The path of its initrd.
    pub initrd: String,
    /// The parameters of its kernel.
    pub kernel_params: Vec<String>,
}

impl Default for Boot {
    /// Returns what every system boots that is not given another ([`Nix::boot`]).
    fn default() -> Boot {
        Boot {
            kernel: "/nix/store/a-linux/bzImage".to_owned(),
            initrd: "/nix/store/b-initrd/initrd".to_owned(),
            kernel_params: vec!["console=ttyS0".to_owned()],
        }
    }
}

/// The digits of nix's base-32 alphabet.
const BASE32: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

/// The kind of content at a store path.
#[derive(Debug, Clone)]
enum Content {
    /// A host's system.
    System,
    /// An app's build, as the path of its WebAssembly.
    App(PathBuf),
    /// An app's source, containing its world, the `deps/` of its own packages, and
    /// `component.toml`.
    Source(PathBuf),
    /// The release's image for a platform.
    Image(Platform),
    /// A derivation.
    Derivation,
}

/// The files of the locket's directory, as nix evaluates them.
pub trait Files: Send + Sync {
    /// Returns the locket's file, as nix evaluates it.
    fn locket(&self) -> Locket;

    /// Returns the output of `#locket` for the directory.
    ///
    /// # Errors
    ///
    /// Returns nix's error if the files do not evaluate.
    fn printed(&self) -> Result<Printed, String>;

    /// Returns the directory with the files of `source`, an app's source in the output of
    /// `#locket`: its `world.wit`, the `deps/` of its own packages, and its `component.toml`.
    fn source(&self, source: &StorePath) -> PathBuf;

    /// Returns the WebAssembly of `build`, an app's build in the output of `#locket`.
    fn component(&self, build: &StorePath) -> PathBuf;
}

/// The state of the in-memory nix.
#[derive(Debug, Default)]
struct State {
    /// The content of each path.
    contents: BTreeMap<StorePath, Content>,
    /// The output of each derivation.
    outputs: BTreeMap<StorePath, StorePath>,
    /// Each machine's store.
    stores: BTreeMap<Name, BTreeSet<StorePath>>,
    /// The directories under which each machine's store is realised.
    roots: BTreeMap<Name, Vec<PathBuf>>,
    /// Each derivation built, with the machine that built it, in order.
    builds: Vec<(Name, StorePath)>,
    /// The derivations whose builds fail.
    failing: BTreeSet<StorePath>,
    /// Whether builds wait for [`Nix::release`].
    holding: bool,
    /// The builds, and the paths of a copy, that wait for [`Nix::release`].
    paused: Vec<oneshot::Sender<()>>,
    /// The number of paths that copies from a machine's store send before the next waits for
    /// [`Nix::release`]. Copies from any other store do not wait.
    sending: BTreeMap<Name, usize>,
    /// The public key of each key that signed a path in a machine's store, as nix writes it.
    signers: BTreeMap<(Name, StorePath), BTreeSet<String>>,
    /// What each system boots, if it is not [`Boot::default`].
    boots: BTreeMap<StorePath, Boot>,
    /// The paths each path refers to, for paths that have references.
    references: BTreeMap<StorePath, Vec<StorePath>>,
    /// Each path `nix copy` added, with the machine it added it to, in order.
    copied: Vec<(Name, StorePath)>,
    /// The machines whose `nix copy` fails, as it does while the daemon does not answer.
    unanswered: BTreeSet<Name>,
}

/// An in-memory nix. Clones share the same state.
#[derive(Clone)]
pub struct Nix {
    /// The locket's directory.
    directory: PathBuf,
    files: Arc<dyn Files>,
    state: Arc<Mutex<State>>,
}

impl fmt::Debug for Nix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Nix")
            .field("directory", &self.directory)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Nix {
    /// Creates a nix that evaluates the locket's directory `directory`, an absolute path, to
    /// what `files` evaluate to.
    #[must_use]
    pub fn new(directory: PathBuf, files: Arc<dyn Files>) -> Nix {
        Nix {
            directory,
            files,
            state: Arc::default(),
        }
    }

    /// Returns the locket's file, as nix evaluates it.
    #[must_use]
    pub fn locket(&self) -> Locket {
        self.files.locket()
    }

    /// Records the derivation of `system`, whose output an evaluation or a build of it then
    /// knows.
    pub fn instantiate(&self, system: &System) {
        instantiate(&mut self.state.lock(), system);
    }

    /// Puts in each store what the hosts have once they run `declaration`: each host's system and
    /// apps, and in the builder's the derivation of each build, with the output of each that it
    /// builds.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    pub fn declared(&self, declaration: &Declaration) -> io::Result<()> {
        let state = &mut *self.state.lock();
        for host in declaration.hosts.keys() {
            for built in declaration.holds(host) {
                let system = declaration.hosts[host].system.as_ref() == Some(built);
                let content = match system {
                    true => Content::System,
                    false => Content::App(self.files.component(&built.path)),
                };
                state.contents.insert(built.path.clone(), content);
                let derivation = &built.derivation.path;
                state
                    .contents
                    .insert(derivation.clone(), Content::Derivation);
                state.outputs.insert(derivation.clone(), built.path.clone());
            }
            let held = declaration.holds(host).map(|built| built.path.clone());
            let held: Vec<StorePath> = held.collect();
            add(state, host, held)?;
            if declaration.builds_own(host)
                && let Some(system) = &declaration.hosts[host].system
            {
                add(state, host, [system.derivation.path.clone()])?;
            }
        }
        let builder = &declaration.builder.host;
        for built in declaration.builds() {
            let own = declaration.hosts.iter().any(|(host, declared)| {
                declared.system.as_ref() == Some(built) && declaration.builds_own(host)
            });
            let output = (!own).then(|| built.path.clone());
            let derivation = built.derivation.path.clone();
            add(state, builder, output.into_iter().chain([derivation]))?;
        }
        Ok(())
    }

    /// Records each derivation of `printed`, the output of `#locket`, and the files of each app.
    fn register(&self, printed: &Printed) {
        let mut state = self.state.lock();
        for evaluation in printed.hosts.values().flat_map(BTreeMap::values) {
            instantiate(&mut state, &evaluation.system);
        }
        for input in printed.apps.values().flat_map(BTreeMap::values) {
            let source = Content::Source(self.files.source(&input.source));
            state.contents.insert(input.source.clone(), source);
            for package in input.packages.values() {
                instantiate(&mut state, package);
                let build = Content::App(self.files.component(&package.path));
                state.contents.insert(package.path.clone(), build);
            }
        }
    }

    /// Sets `boot` as what the system `path` boots, so that a switch to it from a system that boots
    /// another restarts the host.
    pub fn boot(&self, path: &StorePath, boot: Boot) {
        self.state.lock().boots.insert(path.clone(), boot);
    }

    /// Makes each build of `derivation` fail and write nix's final lines.
    pub fn fail(&self, derivation: &StorePath) {
        self.state.lock().failing.insert(derivation.clone());
    }

    /// Makes each `nix copy` on `machine` from now on fail, as it does while the daemon does not
    /// answer, or succeed again.
    pub fn answer_copies(&self, machine: &Name, answering: bool) {
        let mut state = self.state.lock();
        if answering {
            state.unanswered.remove(machine);
        } else {
            state.unanswered.insert(machine.clone());
        }
    }

    /// Pauses each build from now on until [`Nix::release`] is called.
    pub fn hold(&self) {
        self.state.lock().holding = true;
    }

    /// Lets copies from the store of `machine` send `paths` more paths, and pauses each path after
    /// them until [`Nix::release`] is called.
    pub fn hold_copies(&self, machine: &Name, paths: usize) {
        self.state.lock().sending.insert(machine.clone(), paths);
    }

    /// Returns the number of builds and copies that wait for [`Nix::release`].
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.state.lock().paused.len()
    }

    /// Returns once a copy from the store of `machine` may send its next path.
    pub(crate) async fn sent(&self, machine: &Name) {
        let released = {
            let mut state = self.state.lock();
            match state.sending.get_mut(machine) {
                None => return,
                Some(0) => {}
                Some(paths) => {
                    *paths -= 1;
                    return;
                }
            }
            let (sender, receiver) = oneshot::channel();
            state.paused.push(sender);
            receiver
        };
        drop(released.await);
    }

    /// Ends each paused build and copy, and stops pausing later ones.
    pub fn release(&self) {
        let paused = {
            let mut state = self.state.lock();
            state.holding = false;
            state.sending.clear();
            std::mem::take(&mut state.paused)
        };
        for build in paused {
            let _unheard = build.send(());
        }
    }

    /// Returns each realised derivation with the machine that built it, in order.
    #[must_use]
    pub fn builds(&self) -> Vec<(Name, StorePath)> {
        self.state.lock().builds.clone()
    }

    /// Returns whether the store of `machine` contains `path`.
    #[must_use]
    pub fn holds(&self, machine: &Name, path: &StorePath) -> bool {
        self.state
            .lock()
            .stores
            .get(machine)
            .is_some_and(|store| store.contains(path))
    }

    /// Returns each path that `nix copy` added to the store of `machine`, in order.
    #[must_use]
    pub fn copied(&self, machine: &Name) -> Vec<StorePath> {
        let copied = self.state.lock().copied.clone().into_iter();
        let copied = copied.filter(|(copier, _)| copier == machine);
        copied.map(|(_, path)| path).collect()
    }

    /// Returns each path in the store of `machine`.
    #[must_use]
    pub fn store(&self, machine: &Name) -> BTreeSet<StorePath> {
        let state = self.state.lock();
        state.stores.get(machine).cloned().unwrap_or_default()
    }

    /// Returns whether a `nix copy` on `machine` reaches its daemon ([`Nix::answer_copies`]).
    pub(crate) fn answers(&self, machine: &Name) -> bool {
        !self.state.lock().unanswered.contains(machine)
    }

    /// Adds the path of `info` to the store of `machine`, as a copy that has received it does.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    pub(crate) fn copy(&self, machine: &Name, info: Info) -> io::Result<()> {
        let Info { path, signers, .. } = info;
        let mut state = self.state.lock();
        state.copied.push((machine.clone(), path.clone()));
        state
            .signers
            .insert((machine.clone(), path.clone()), signers);
        add(&mut state, machine, [path])
    }

    /// Records that `path` refers to `references`. Its closure then contains them, a build of it
    /// makes them, and a copy adds them with it where the store lacks them.
    pub fn refer(&self, path: &StorePath, references: &[StorePath]) {
        let mut state = self.state.lock();
        state.references.insert(path.clone(), references.to_vec());
    }

    /// Also realises the store of `machine` under `root`.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    pub fn root(&self, machine: &Name, root: PathBuf) -> io::Result<()> {
        let mut state = self.state.lock();
        let stored: Vec<StorePath> = state
            .stores
            .get(machine)
            .map(|store| store.iter().cloned().collect())
            .unwrap_or_default();
        for path in &stored {
            realise(&state, &root, path)?;
        }
        let roots = state.roots.entry(machine.clone()).or_default();
        if !roots.contains(&root) {
            roots.push(root);
        }
        Ok(())
    }

    /// Adds `paths` to the store of `machine`, realised under each of its roots.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    fn add(&self, machine: &Name, paths: impl IntoIterator<Item = StorePath>) -> io::Result<()> {
        let mut state = self.state.lock();
        add(&mut state, machine, paths)
    }

    /// Empties the store of `machine` and forgets its roots, as for a recreated machine.
    pub(crate) fn forget(&self, machine: &Name) {
        let mut state = self.state.lock();
        state.stores.remove(machine);
        state.roots.remove(machine);
        state.signers.retain(|(signer, _), _| signer != machine);
    }

    /// Returns `system`, or the system of the image that the machine of `host` is created from if
    /// it is `None`, and puts it in the machine's store, which is realised once the host starts
    /// ([`Nix::root`]).
    pub(crate) fn booted(&self, host: &Name, system: Option<&StorePath>) -> StorePath {
        let image = || path(&format!("system-{host}-0"));
        let system = system.cloned().unwrap_or_else(image);
        let mut state = self.state.lock();
        state.contents.insert(system.clone(), Content::System);
        let store = state.stores.entry(host.clone()).or_default();
        store.insert(system.clone());
        system
    }

    /// Runs `nix` with `words` on `machine`, where its standard input is `stdin`. The modelled
    /// invocations, each after nix's global options, are `eval --json` on the locket's flake,
    /// `build --no-link` on a derivation's outputs or on an image, `build --out-link` on a path in
    /// the store, `store sign` of a path's closure with the key on standard input, and `derivation
    /// show`. Any other invocation exits unsuccessfully.
    ///
    /// # Errors
    ///
    /// Returns the error of a file of the simulation that is not read or written.
    pub(crate) async fn nix(
        &self,
        machine: &Name,
        words: &[&str],
        stdin: &[u8],
    ) -> io::Result<Output> {
        let mut words = words;
        while let [
            "--extra-experimental-features" | "--log-format",
            _,
            rest @ ..,
        ] = words
        {
            words = rest;
        }
        match words {
            ["eval", "--json", installable] => self.eval(machine, installable),
            ["build", "--no-link", "--print-out-paths", installable] => {
                self.realise(machine, installable).await
            }
            ["build", "--out-link", link, path] => self.root_at(machine, link, path),
            [
                "store",
                "sign",
                "--key-file",
                "/dev/stdin",
                "--recursive",
                path,
            ] => Ok(self.sign(machine, path, stdin)),
            ["derivation", "show", derivations @ ..] => Ok(self.show(machine, derivations)),
            _ => Ok(unmodelled()),
        }
    }

    /// Prints `derivations` as `nix derivation show` does: of a system's, the attributes with which
    /// NixOS links what it boots. Fails if the store of `machine` lacks one.
    fn show(&self, machine: &Name, derivations: &[&str]) -> Output {
        let state = self.state.lock();
        let mut shown = serde_json::Map::new();
        for path in derivations {
            let derivation = path.parse::<StorePath>().ok();
            let stored = derivation.filter(|derivation| {
                let store = state.stores.get(machine);
                store.is_some_and(|store| store.contains(derivation))
            });
            let Some(derivation) = stored else {
                return Output::failed(&format!("error: path '{path}' is not valid"), 1);
            };
            let system = state.outputs.get(&derivation);
            let boot = system.and_then(|system| state.boots.get(system)).cloned();
            let Boot {
                kernel,
                initrd,
                kernel_params,
            } = boot.unwrap_or_default();
            let build = format!("ln -s {kernel} $out/kernel\nln -s {initrd} $out/initrd\n");
            let attributes = json!({ "buildCommand": build, "kernelParams": kernel_params });
            let name = path.trim_start_matches("/nix/store/").to_owned();
            shown.insert(name, json!({ "structuredAttrs": attributes }));
        }
        Output::ok(json!({ "derivations": shown, "version": 4 }).to_string())
    }

    /// Evaluates `installable` as `nix eval --json` does. The supported attributes are `locket`
    /// of the locket's flake and its `lockets`. An evaluation fetches each app's source and
    /// instantiates each derivation into the store of `machine`.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    fn eval(&self, machine: &Name, installable: &str) -> io::Result<Output> {
        let Some((flake, attribute)) = installable.split_once('#') else {
            return Ok(unknown(installable));
        };
        if self.directory != Path::new(flake) {
            return Ok(unknown(flake));
        }
        let printed = match self.files.printed() {
            Ok(printed) => printed,
            Err(error) => return Ok(Output::failed(&error, 1)),
        };
        self.register(&printed);
        let json = match attribute {
            "locket" => serde_json::to_string(&printed),
            "locket.lockets" => serde_json::to_string(&printed.lockets),
            _ => return Ok(unprovided(flake, attribute)),
        };
        let derivations = printed
            .hosts
            .values()
            .flat_map(BTreeMap::values)
            .map(|evaluation| evaluation.system.derivation.clone());
        let inputs = printed.apps.values().flat_map(BTreeMap::values);
        let fetched = inputs.flat_map(|input| {
            let packages = input.packages.values();
            let derivations = packages.map(|package| package.derivation.clone());
            derivations.chain([input.source.clone()])
        });
        self.add(machine, derivations.chain(fetched).collect::<Vec<_>>())?;
        Ok(Output::ok(json.expect("what nix prints is JSON")))
    }

    /// Signs each path of the closure of `path` in the store of `machine` with the key `secret`, as
    /// `nix store sign` does. The public key is that of the key's secret half, whichever public key
    /// is written beside it, as each signature is of the secret half.
    fn sign(&self, machine: &Name, path: &str, secret: &[u8]) -> Output {
        let path = match self.valid(machine, path) {
            Ok(path) => path,
            Err(failed) => return failed,
        };
        let public = || {
            let (name, pair) = std::str::from_utf8(secret).ok()?.split_once(':')?;
            let pair = STANDARD.decode(pair).ok()?;
            let secret = pair.first_chunk()?;
            Some(PublicKey::of(name.to_owned(), secret).to_string())
        };
        let Some(public) = public() else {
            return Output::failed("error: secret key is corrupt", 1);
        };
        for Info { path, .. } in self.closure(machine, &[path]) {
            let mut state = self.state.lock();
            let signers = state.signers.entry((machine.clone(), path)).or_default();
            signers.insert(public.clone());
        }
        Output::ok(Vec::new())
    }

    /// Returns the store path `path`, or nix's error if the store of `machine` lacks it.
    fn valid(&self, machine: &Name, path: &str) -> Result<StorePath, Output> {
        let [path] = <[StorePath; 1]>::try_from(store_paths(&[path])?).expect("one path");
        match self.holds(machine, &path) {
            true => Ok(path),
            false => Err(Output::failed(
                &format!("error: path '{path}' is not valid"),
                1,
            )),
        }
    }

    /// Realises `installable` and prints its output, as `nix build --no-link --print-out-paths`
    /// does. `installable` is either the image of a platform declared by the locket's flake, or
    /// the outputs of a derivation, as `<derivation>^*` or `^out`.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    async fn realise(&self, machine: &Name, installable: &str) -> io::Result<Output> {
        if let Some((flake, attribute)) = installable.split_once('#') {
            if self.directory != Path::new(flake) {
                return Ok(unknown(flake));
            }
            let platform = (attribute.strip_prefix("packages."))
                .and_then(|image| image.strip_suffix(".image"))
                .and_then(|platform| platform.parse().ok());
            let Some(platform) = platform else {
                return Ok(unprovided(flake, attribute));
            };
            let image = path(&format!("image-{platform}"));
            self.state
                .lock()
                .contents
                .insert(image.clone(), Content::Image(platform));
            self.add(machine, [image.clone()])?;
            return Ok(Output::ok(format!("{image}\n")));
        }
        let derivation = (installable.strip_suffix("^*"))
            .or_else(|| installable.strip_suffix("^out"))
            .filter(|derivation| derivation.ends_with(".drv"));
        let Some(derivation) = derivation.and_then(|derivation| derivation.parse().ok()) else {
            let message = format!("error: '{installable}' is no installable");
            return Ok(Output::failed(&message, 1));
        };
        self.build(machine, &derivation).await
    }

    /// Builds `derivation` in the store of `machine`, after paused builds are released, unless the
    /// store has its output.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    async fn build(&self, machine: &Name, derivation: &StorePath) -> io::Result<Output> {
        let waiting = {
            let mut state = self.state.lock();
            if let Some(output) = state.outputs.get(derivation)
                && let Some(store) = state.stores.get(machine)
                && store.contains(output)
            {
                return Ok(Output::ok(format!("{output}\n")));
            }
            state.builds.push((machine.clone(), derivation.clone()));
            state.holding.then(|| {
                let (sender, receiver) = oneshot::channel();
                state.paused.push(sender);
                receiver
            })
        };
        if let Some(released) = waiting {
            drop(released.await);
        }
        let mut state = self.state.lock();
        let stored = state
            .stores
            .get(machine)
            .is_some_and(|store| store.contains(derivation));
        let output = state.outputs.get(derivation).cloned();
        let output = match output {
            Some(output) if stored && !state.failing.contains(derivation) => output,
            _ => {
                let message = format!("error: builder for '{derivation}' failed with exit code 1");
                let error = json!({ "action": "msg", "level": 0, "msg": message });
                return Ok(Output::failed(&format!("@nix {error}\n"), 1));
            }
        };
        let references = state.references.get(&output).cloned().unwrap_or_default();
        add(&mut state, machine, references.into_iter().chain([output.clone()]))?;
        Ok(Output::ok(format!("{output}\n")))
    }

    /// Runs `nix-store` with `words` on `machine`: `--check-validity --print-invalid`, the one
    /// invocation modelled besides `--serve` ([`serve`](crate::serve::serve)).
    pub(crate) fn nix_store(&self, machine: &Name, words: &[&str]) -> Output {
        let words = match words {
            ["--log-format", _, words @ ..] => words,
            words => words,
        };
        let ["--check-validity", "--print-invalid", words @ ..] = words else {
            return Output::failed("error: unknown operation", 1);
        };
        match store_paths(words) {
            Ok(paths) => {
                let invalid = paths.iter().filter(|path| !self.holds(machine, path));
                Output::ok(invalid.map(|path| format!("{path}\n")).collect::<String>())
            }
            Err(failed) => failed,
        }
    }

    /// Returns what the store of `machine` says of each path of the closure of `paths`. Each appears
    /// once, after the paths it refers to.
    pub(crate) fn closure(&self, machine: &Name, paths: &[StorePath]) -> Vec<Info> {
        let state = self.state.lock();
        let mut closure = Vec::new();
        let mut seen = BTreeSet::new();
        let mut pending: Vec<(StorePath, bool)> = paths
            .iter()
            .rev()
            .map(|path| (path.clone(), false))
            .collect();
        while let Some((path, visited)) = pending.pop() {
            if visited {
                closure.push(path);
            } else if seen.insert(path.clone()) {
                pending.push((path.clone(), true));
                let references = state.references.get(&path).into_iter().flatten().rev();
                pending.extend(references.map(|reference| (reference.clone(), false)));
            }
        }
        let info = |path: StorePath| {
            let content = state.contents.get(&path);
            let addressed = matches!(content, Some(Content::Derivation | Content::Source(_)));
            let signers = state.signers.get(&(machine.clone(), path.clone()));
            Info {
                signers: signers.cloned().unwrap_or_default(),
                addressed,
                path,
            }
        };
        closure.into_iter().map(info).collect()
    }

    /// Under each root of `machine`, links `link` to `path`, as `nix build --out-link` makes a root of
    /// the garbage collector for a path in the store, a derivation as it is.
    ///
    /// # Errors
    ///
    /// Returns the error of a link that cannot be written.
    fn root_at(&self, machine: &Name, link: &str, path: &str) -> io::Result<Output> {
        let path = match self.valid(machine, path) {
            Ok(path) => path,
            Err(failed) => return Ok(failed),
        };
        let roots = self.state.lock().roots.get(machine).cloned();
        for root in roots.unwrap_or_default() {
            let file = root.join(link.trim_start_matches('/'));
            if let Some(parent) = file.parent() {
                fs_err::create_dir_all(parent)?;
            }
            drop(std::fs::remove_file(&file));
            fs_err::os::unix::fs::symlink(path.as_str(), &file)?;
        }
        Ok(Output::ok(Vec::new()))
    }

    /// Returns the platform of `host` in the locket's file, or `None` if it has no such host.
    pub(crate) fn configured(&self, host: &Name) -> Option<Platform> {
        Some(self.locket().hosts.get(host)?.platform)
    }
}

/// Returns the store paths `words`, or nix's error for the first that is not one.
fn store_paths(words: &[&str]) -> Result<Vec<StorePath>, Output> {
    let parsed = words.iter().map(|word| {
        let invalid =
            |_| Output::failed(&format!("error: path '{word}' is not in the Nix store"), 1);
        word.parse().map_err(invalid)
    });
    parsed.collect()
}

/// Returns the output of an invocation of nix that the stand-in does not model.
fn unmodelled() -> Output {
    Output::failed("error: an invocation of nix not modelled", 1)
}

/// Returns the store path of `name`: `/nix/store/<digest>-<name>`, where the digest is 32
/// characters of nix's base-32 alphabet derived from `name`.
fn path(name: &str) -> StorePath {
    let digest = digest(&SHA256, name.as_bytes());
    let digest: String = (digest.as_ref().iter())
        .map(|byte| char::from(BASE32[usize::from(byte % 32)]))
        .collect();
    let path = format!("/nix/store/{digest}-{name}").parse();
    path.expect("a digest of nix's base-32 alphabet and a name of the stand-in are a store path")
}

/// Returns nix's error for the flake `reference`, which it cannot find.
fn unknown(reference: &str) -> Output {
    Output::failed(&format!("error: cannot find flake '{reference}'"), 1)
}

/// Returns nix's error for an attribute that the flake `flake` does not provide.
fn unprovided(flake: &str, attribute: &str) -> Output {
    let message = format!("error: flake '{flake}' does not provide attribute '{attribute}'");
    Output::failed(&message, 1)
}

/// Records the output of the derivation of `system`.
fn instantiate(state: &mut State, system: &System) {
    state.contents.insert(system.path.clone(), Content::System);
    state
        .contents
        .insert(system.derivation.clone(), Content::Derivation);
    state
        .outputs
        .insert(system.derivation.clone(), system.path.clone());
}

/// Adds `paths` to the store of `machine`, realising each under each of the machine's roots.
///
/// # Errors
///
/// Returns the error of a file that cannot be written.
fn add(
    state: &mut State,
    machine: &Name,
    paths: impl IntoIterator<Item = StorePath>,
) -> io::Result<()> {
    let roots = state.roots.get(machine).cloned().unwrap_or_default();
    for path in paths {
        for root in &roots {
            realise(state, root, &path)?;
        }
        state
            .stores
            .entry(machine.clone())
            .or_default()
            .insert(path);
    }
    Ok(())
}

/// Writes the files of `path` under `root`.
///
/// # Errors
///
/// Returns the error of a file that cannot be written.
fn realise(state: &State, root: &Path, path: &StorePath) -> io::Result<()> {
    let directory = root.join(path.as_str().trim_start_matches('/'));
    match state.contents.get(path) {
        Some(Content::System) => {
            let boot = state.boots.get(path).cloned().unwrap_or_default();
            let bootspec = json!({ "org.nixos.bootspec.v1": boot });
            fs_err::create_dir_all(directory.join("etc"))?;
            fs_err::write(directory.join("boot.json"), bootspec.to_string())?;
            fs_err::write(directory.join("etc/fstab"), "none / tmpfs mode=0755 0 0\n")
        }
        Some(Content::App(wasm)) => {
            fs_err::create_dir_all(&directory)?;
            symlink(wasm, &directory.join(schema::declaration::WASM))
        }
        Some(Content::Source(source)) => {
            if let Some(parent) = directory.parent() {
                fs_err::create_dir_all(parent)?;
            }
            symlink(source, &directory)
        }
        Some(Content::Image(platform)) => {
            fs_err::create_dir_all(&directory)?;
            let disk = crate::vendors::frame(&crate::vendors::disk());
            fs_err::write(directory.join(format!("base-{platform}.raw.zst")), disk)
        }
        Some(Content::Derivation) => {
            if let Some(parent) = directory.parent() {
                fs_err::create_dir_all(parent)?;
            }
            fs_err::write(directory, "")
        }
        None => Ok(()),
    }
}

/// Links `link` to `target`, unless `link` already exists.
///
/// # Errors
///
/// Returns the error of a link that cannot be written.
pub(crate) fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    match fs_err::os::unix::fs::symlink(target, link) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    }
}
