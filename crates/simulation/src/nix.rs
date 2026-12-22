//! [`Nix`]: an in-memory nix, run by every host and by the command.
//!
//! It evaluates the locket's directory to what its [`Files`] evaluate to, the output of `#locket`
//! ([`Printed`], serialized in the form `manifest` reads). Each machine has a store of paths:
//! - an evaluation instantiates derivations in the store of the machine that evaluates;
//! - a build realises a derivation that is in the store;
//! - `nix-store --dump-db` prints the registration of a path, with its references
//!   ([`Nix::refer`]), and `--dump` its NAR, a few bytes that name it;
//! - `nix copy --from file://<directory>` adds paths from a binary cache in a directory of the
//!   machine, with the paths they refer to that the store lacks, and refuses a path whose narinfo
//!   or NAR the cache lacks, whose NAR does not match its narinfo, or that no trusted key signed
//!   ([`Nix::copied`]), and records each path the cache holds, which its machine wrote there
//!   ([`Nix::written`]);
//! - `--add-root` links each root under the machine's roots;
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
use manifest::{Locket, Printed, System};
use parking_lot::Mutex;
use schema::Name;
use schema::declaration::{Built, Declaration, Platform};
use schema::nix::StorePath;
use schema::nix::narinfo::{CacheKey, Hash, NarInfo};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;

use crate::programs::Output;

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
    /// The builds that wait for [`Nix::release`].
    paused: Vec<oneshot::Sender<()>>,
    /// What each system boots, if it is not [`Boot::default`].
    boots: BTreeMap<StorePath, Boot>,
    /// The paths each path refers to, for paths that have references.
    references: BTreeMap<StorePath, Vec<StorePath>>,
    /// Each path `nix copy` added, with the machine it added it to, in order.
    copied: Vec<(Name, StorePath)>,
    /// Each path whose narinfo was in the binary cache that a machine's `nix copy` read, with
    /// the machine, in order.
    written: Vec<(Name, StorePath)>,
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
    /// apps, and on the builder of each platform the derivations it builds, with their outputs.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    pub fn declared(&self, declaration: &Declaration) -> io::Result<()> {
        let state = &mut *self.state.lock();
        for host in declaration.hosts.keys() {
            let outputs = |built: &Built| [built.path.clone(), built.derivation.path.clone()];
            let held = declaration.holds(host).map(|built| built.path.clone());
            let builds = declaration.builds(host).flat_map(outputs);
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
            let paths: Vec<StorePath> = held.chain(builds).collect();
            add(state, host, paths)?;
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

    /// Ends each paused build, and stops pausing later builds.
    pub fn release(&self) {
        let paused = {
            let mut state = self.state.lock();
            state.holding = false;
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

    /// Returns each path that `machine` wrote to a binary cache in a directory before it added
    /// from the cache with `nix copy`, whether or not the copy added it: each path whose narinfo
    /// the cache held, in order.
    #[must_use]
    pub fn written(&self, machine: &Name) -> Vec<StorePath> {
        let written = self.state.lock().written.clone().into_iter();
        let written = written.filter(|(writer, _)| writer == machine);
        written.map(|(_, path)| path).collect()
    }

    /// Returns each path in the store of `machine`.
    #[must_use]
    pub fn store(&self, machine: &Name) -> BTreeSet<StorePath> {
        let state = self.state.lock();
        state.stores.get(machine).cloned().unwrap_or_default()
    }

    /// Records that `path` refers to `references`. Its closure and its registration then contain
    /// them, and a copy adds them with it where the store lacks them.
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

    /// Runs `nix` with `words` on `machine`, for a kernel whose files are under `root`. The
    /// modelled invocations, each after nix's global options, are `eval --json` on the locket's
    /// flake, `build --no-link` on a derivation's outputs or on an image, `copy --from` a binary
    /// cache in a directory, and `derivation show`. Any other invocation exits unsuccessfully.
    ///
    /// # Errors
    ///
    /// Returns the error of a file of the simulation that is not read or written.
    pub(crate) async fn nix(
        &self,
        machine: &Name,
        root: &Path,
        words: &[&str],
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
                self.realise(machine, installable, true).await
            }
            ["build", "--no-link", installable] => self.realise(machine, installable, false).await,
            ["copy", "--from", url, rest @ ..] => self.copy(machine, root, url, rest),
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

    /// Realises `installable` as `nix build --no-link` does, printing its output if `printing` is
    /// true. `installable` is either the image of a platform declared by the locket's flake, or
    /// the outputs of a derivation, as `<derivation>^*` or `^out`.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    async fn realise(
        &self,
        machine: &Name,
        installable: &str,
        printing: bool,
    ) -> io::Result<Output> {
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
            return Ok(Output::ok(printed(printing, &image)));
        }
        let derivation = (installable.strip_suffix("^*"))
            .or_else(|| installable.strip_suffix("^out"))
            .filter(|derivation| derivation.ends_with(".drv"));
        let Some(derivation) = derivation.and_then(|derivation| derivation.parse().ok()) else {
            let message = format!("error: '{installable}' is no installable");
            return Ok(Output::failed(&message, 1));
        };
        self.build(machine, &derivation, printing).await
    }

    /// Builds `derivation` in the store of `machine`, after paused builds are released.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    async fn build(
        &self,
        machine: &Name,
        derivation: &StorePath,
        printing: bool,
    ) -> io::Result<Output> {
        let waiting = {
            let mut state = self.state.lock();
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
        add(&mut state, machine, [output.clone()])?;
        Ok(Output::ok(printed(printing, &output)))
    }

    /// Runs `nix-store` with `words` on `machine`.
    ///
    /// # Errors
    ///
    /// Returns the error of a file of the simulation that is not written.
    pub(crate) fn nix_store(&self, machine: &Name, words: &[&str]) -> io::Result<Output> {
        let words = match words {
            ["--log-format", _, words @ ..] => words,
            words => words,
        };
        let (operation, link, words) = match words {
            ["--realise", operation @ "--add-root", link, words @ ..] => (*operation, *link, words),
            ["--query", operation @ "--requisites", words @ ..]
            | [
                "--check-validity",
                operation @ "--print-invalid",
                words @ ..,
            ]
            | ["--realise", operation @ "--ignore-unknown", words @ ..]
            | [operation @ ("--dump-db" | "--dump"), words @ ..] => (*operation, "", words),
            _ => return Ok(Output::failed("error: unknown operation", 1)),
        };
        let mut paths = match store_paths(words) {
            Ok(paths) => paths,
            Err(failed) => return Ok(failed),
        };
        let lines = |paths: &[StorePath]| -> String {
            paths.iter().map(|path| format!("{path}\n")).collect()
        };
        let (valid, invalid): (Vec<StorePath>, Vec<StorePath>) =
            (paths.iter().cloned()).partition(|path| self.holds(machine, path));
        match operation {
            "--print-invalid" => return Ok(Output::ok(lines(&invalid))),
            "--ignore-unknown" => return Ok(Output::ok(lines(&valid))),
            _ => {}
        }
        if let Some(path) = invalid.first() {
            let message = format!("error: path '{path}' is not valid");
            return Ok(Output::failed(&message, 1));
        }
        Ok(match operation {
            "--requisites" => Output::ok(lines(&self.closure(&paths))),
            "--add-root" => {
                self.link(machine, link, &paths)?;
                Output::ok(lines(&paths))
            }
            "--dump-db" => {
                paths.sort();
                paths.dedup();
                let registered = paths.iter().map(|path| self.registration(path));
                Output::ok(registered.collect::<String>())
            }
            "--dump" => Output::ok(paths.iter().flat_map(nar).collect::<Vec<u8>>()),
            _ => Output::failed("error: unknown operation", 1),
        })
    }

    /// Returns the closure of `paths`. Each path appears once, after the paths it refers to.
    fn closure(&self, paths: &[StorePath]) -> Vec<StorePath> {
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
        closure
    }

    /// Under each root of `machine`, links `link` to the first of `paths` and `<link>-<n>` to the
    /// `n`th path, as `nix-store --add-root` creates garbage collector roots.
    ///
    /// # Errors
    ///
    /// Returns the error of a link that cannot be written.
    fn link(&self, machine: &Name, link: &str, paths: &[StorePath]) -> io::Result<()> {
        let roots = self
            .state
            .lock()
            .roots
            .get(machine)
            .cloned()
            .unwrap_or_default();
        for root in roots {
            for (index, path) in paths.iter().enumerate() {
                let name = match index {
                    0 => link.to_owned(),
                    index => format!("{link}-{}", index + 1),
                };
                let file = root.join(name.trim_start_matches('/'));
                if let Some(parent) = file.parent() {
                    fs_err::create_dir_all(parent)?;
                }
                drop(std::fs::remove_file(&file));
                fs_err::os::unix::fs::symlink(path.as_str(), &file)?;
            }
        }
        Ok(())
    }

    /// Returns the registration of `path`, as `nix-store --dump-db` prints it: the path, the
    /// SHA-256 of its NAR in hexadecimal, the NAR's size, its derivation, and its references.
    fn registration(&self, path: &StorePath) -> String {
        let state = self.state.lock();
        let nar = nar(path);
        let hash: String = digest(&SHA256, &nar)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let deriver = (state.outputs.iter())
            .find(|(_, output)| *output == path)
            .map(|(derivation, _)| derivation.to_string())
            .unwrap_or_default();
        let references = state.references.get(path).cloned().unwrap_or_default();
        let mut registration = format!(
            "{path}\n{hash}\n{}\n{deriver}\n{}\n",
            nar.len(),
            references.len()
        );
        for reference in references {
            registration.push_str(&format!("{reference}\n"));
        }
        registration
    }

    /// Adds `words`' paths to the store of `machine` from the binary cache at `url`, a directory
    /// under `root`, the files of the kernel that runs it, as `nix copy --from` does: with each
    /// path they refer to that the store lacks. `words` is `--option trusted-public-keys <keys>`, then the paths. Refuses the copy,
    /// adding nothing, at a path whose narinfo or NAR the cache lacks, whose NAR does not match
    /// its narinfo, or which no trusted key signed.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that cannot be written.
    fn copy(&self, machine: &Name, root: &Path, url: &str, words: &[&str]) -> io::Result<Output> {
        let failed = |message: &str| Ok(Output::failed(message, 1));
        let ["--option", "trusted-public-keys", keys, copied @ ..] = words else {
            return Ok(unmodelled());
        };
        let trusted = keys.split_whitespace().map(str::parse::<CacheKey>);
        let Ok(trusted) = trusted.collect::<Result<Vec<_>, _>>() else {
            return failed("error: invalid public key");
        };
        let mut state = self.state.lock();
        let Some(directory) = url.strip_prefix("file://") else {
            return failed(&format!("error: no binary cache at '{url}'"));
        };
        let cache = root.join(directory.trim_start_matches('/'));
        let written = narinfos(&cache).into_iter();
        state
            .written
            .extend(written.map(|path| (machine.clone(), path)));
        if state.unanswered.contains(machine) {
            let socket = "/nix/var/nix/daemon-socket/socket";
            return failed(&format!("error: cannot connect to socket at '{socket}'"));
        }
        let mut pending = match store_paths(copied) {
            Ok(paths) => paths,
            Err(refused) => return Ok(refused),
        };
        let (mut adding, mut seen) = (Vec::new(), BTreeSet::new());
        while let Some(path) = pending.pop() {
            let stored = state
                .stores
                .get(machine)
                .is_some_and(|store| store.contains(&path));
            if stored || !seen.insert(path.clone()) {
                continue;
            }
            match cached(&cache, &path, &trusted) {
                Ok(narinfo) => pending.extend(narinfo.references),
                Err(refused) => return failed(&refused),
            }
            adding.push(path);
        }
        let copies = adding.iter().map(|path| (machine.clone(), path.clone()));
        state.copied.extend(copies);
        add(&mut state, machine, adding)?;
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

/// Returns the NAR of `path`: a few bytes that name it.
fn nar(path: &StorePath) -> Vec<u8> {
    format!("nix-archive-1 {path}\n").into_bytes()
}

/// Returns the narinfo of `path` in the binary cache in the directory `cache`, as `nix copy`
/// reads it: one whose NAR is in the cache and matches it, signed by a key of `trusted`.
/// Otherwise, returns nix's error.
fn cached(cache: &Path, path: &StorePath, trusted: &[CacheKey]) -> Result<NarInfo, String> {
    let unavailable = || format!("error: path '{path}' is not available in the binary cache");
    let file = cache.join(format!("{}.narinfo", path.hash_part()));
    let text = std::fs::read_to_string(file).map_err(|_| unavailable())?;
    let invalid = || format!("error: the narinfo of '{path}' is invalid");
    let narinfo: NarInfo = text.parse().map_err(|_| invalid())?;
    let written = std::fs::read(cache.join(&narinfo.url)).map_err(|_| unavailable())?;
    let digest = digest(&SHA256, &written);
    let hash = Hash(digest.as_ref().try_into().expect("a SHA-256 is 32 bytes"));
    let size = u64::try_from(written.len()).expect("a NAR's size fits in 64 bits");
    let matches = narinfo.path == *path && hash == narinfo.nar_hash && size == narinfo.nar_size;
    if !matches || written != nar(path) {
        return Err(format!(
            "error: the NAR of '{path}' does not match its narinfo"
        ));
    }
    if !trusted.iter().any(|key| narinfo.verifies(key)) {
        return Err(format!(
            "error: cannot add path '{path}' because it lacks a signature by a trusted key"
        ));
    }
    Ok(narinfo)
}

/// Returns the path of each narinfo in the binary cache in the directory `cache`, in order.
fn narinfos(cache: &Path) -> Vec<StorePath> {
    let entries = std::fs::read_dir(cache).into_iter().flatten().flatten();
    let files = entries.map(|entry| entry.path()).filter(|file| {
        file.extension()
            .is_some_and(|extension| extension == "narinfo")
    });
    let texts = files.filter_map(|file| std::fs::read_to_string(file).ok());
    let narinfos = texts.filter_map(|text| text.parse::<NarInfo>().ok());
    let mut paths: Vec<StorePath> = narinfos.map(|narinfo| narinfo.path).collect();
    paths.sort();
    paths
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

/// Returns `path` as `nix build` prints it if `printing` is true, and an empty string otherwise.
fn printed(printing: bool, path: &StorePath) -> String {
    match printing {
        true => format!("{path}\n"),
        false => String::new(),
    }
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
