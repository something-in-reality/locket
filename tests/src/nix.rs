//! [`Nix`]: an in-memory nix, run by every host and by the command.
//!
//! It evaluates the locket's directory to the output of `#locket` ([`Printed`], serialized in the
//! form `manifest` reads): the locket's file evaluates to the [`Locket`] a test sets
//! ([`Nix::configure`]), and each host to the system of its generation, plus anything a test
//! configures for its modules ([`Nix::evaluate`]). An app is the flake input of its name,
//! which `flake.lock` locks to a flake of the form `github:<owner>/<repo>` ([`lock`]); a flake is
//! a directory in the tree that contains its world and a built component. Each machine has a
//! store of paths:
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
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aws_lc_rs::digest::{SHA256, digest};
use manifest::{Class, Evaluation, Input, Locket, Printed, Role, System};
use parking_lot::Mutex;
use schema::Name;
use schema::declaration::{Built, Platform};
use schema::nix::StorePath;
use schema::nix::narinfo::{CacheKey, Hash, NarInfo};
use schema::provider::machine::Ports;
use schema::test::path;
use serde_json::json;
use tokio::sync::oneshot;

use crate::programs::Output;

/// The kernel named in every system's bootspec unless a test configures another
/// ([`Nix::kernel`]).
const KERNEL: &str = "a-linux";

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

/// An app's flake: the directory of its source and its built WebAssembly.
#[derive(Debug, Clone)]
struct App {
    source: PathBuf,
    wasm: PathBuf,
}

/// The state of the in-memory nix.
#[derive(Debug, Default)]
struct State {
    /// The locket's directory, whose files are evaluated.
    files: PathBuf,
    /// The locket's file, as nix evaluates it.
    locket: Option<Locket>,
    /// Each host's evaluation, once it has been evaluated or edited.
    evaluations: BTreeMap<Name, Evaluation>,
    /// Each host's generation, which numbers its system.
    generations: BTreeMap<Name, u32>,
    /// Each app's flake, by its reference.
    apps: BTreeMap<String, App>,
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
    /// The kernel named in each system's bootspec, if it is not [`KERNEL`].
    kernels: BTreeMap<StorePath, String>,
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
#[derive(Debug, Clone, Default)]
pub struct Nix(Arc<Mutex<State>>);

impl Nix {
    /// Creates a nix that evaluates the locket's directory `files`, whose file evaluates to
    /// `locket`.
    pub(crate) fn new(files: PathBuf, locket: Locket) -> Nix {
        let state = State {
            files,
            locket: Some(locket),
            ..State::default()
        };
        Nix(Arc::new(Mutex::new(state)))
    }

    /// Edits the locket's file, as nix evaluates it.
    ///
    /// # Panics
    ///
    /// Never panics: the stand-in has a locket from its creation.
    pub fn configure(&self, edit: impl FnOnce(&mut Locket)) {
        edit(self.0.lock().locket.as_mut().expect("a locket"));
    }

    /// Returns the locket's file, as nix evaluates it.
    ///
    /// # Panics
    ///
    /// Never panics: the stand-in has a locket from its creation.
    #[must_use]
    pub fn locket(&self) -> Locket {
        self.0.lock().locket.clone().expect("a locket")
    }

    /// Edits the evaluation of `host`: its hostnames, served hostnames, secrets, buckets, firewall
    /// and system.
    ///
    /// # Panics
    ///
    /// Panics if the locket's files do not declare the host `host`.
    pub fn evaluate(&self, host: &Name, edit: impl FnOnce(&mut Evaluation)) {
        let platform = self.platform(host);
        let mut state = self.0.lock();
        let evaluation = evaluation(&mut state, host, platform);
        edit(evaluation);
        let system = evaluation.system.clone();
        instantiate(&mut state, &system);
    }

    /// Changes a module of `host`, so that its next evaluation produces a new system. Returns
    /// the new system's build.
    ///
    /// # Panics
    ///
    /// Panics if the locket's files do not declare the host `host`.
    pub fn change(&self, host: &Name) -> Built {
        let platform = self.platform(host);
        let mut state = self.0.lock();
        let generation = state.generations.entry(host.clone()).or_insert(1);
        *generation += 1;
        let system = system(host, *generation);
        let evaluation = evaluation(&mut state, host, platform);
        evaluation.system = system.clone();
        let built = evaluation.built();
        instantiate(&mut state, &system);
        built
    }

    /// Sets `kernel` as the kernel named in the bootspec of the system `path`, so that a switch
    /// to it from a system with a different kernel reboots.
    pub fn kernel(&self, path: &StorePath, kernel: &str) {
        self.0
            .lock()
            .kernels
            .insert(path.clone(), kernel.to_owned());
    }

    /// Makes each build of `derivation` fail and write nix's final lines.
    pub fn fail(&self, derivation: &StorePath) {
        self.0.lock().failing.insert(derivation.clone());
    }

    /// Makes each `nix copy` on `machine` from now on fail, as it does while the daemon does not
    /// answer, or succeed again.
    pub fn answer_copies(&self, machine: &Name, answering: bool) {
        let mut state = self.0.lock();
        if answering {
            state.unanswered.remove(machine);
        } else {
            state.unanswered.insert(machine.clone());
        }
    }

    /// Pauses each build from now on until [`Nix::release`] is called.
    pub fn hold(&self) {
        self.0.lock().holding = true;
    }

    /// Ends each paused build, and stops pausing later builds.
    pub fn release(&self) {
        let paused = {
            let mut state = self.0.lock();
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
        self.0.lock().builds.clone()
    }

    /// Returns whether the store of `machine` contains `path`.
    #[must_use]
    pub fn holds(&self, machine: &Name, path: &StorePath) -> bool {
        self.0
            .lock()
            .stores
            .get(machine)
            .is_some_and(|store| store.contains(path))
    }

    /// Returns each path that `nix copy` added to the store of `machine`, in order.
    #[must_use]
    pub fn copied(&self, machine: &Name) -> Vec<StorePath> {
        let copied = self.0.lock().copied.clone().into_iter();
        let copied = copied.filter(|(copier, _)| copier == machine);
        copied.map(|(_, path)| path).collect()
    }

    /// Returns each path that `machine` wrote to a binary cache in a directory before it added
    /// from the cache with `nix copy`, whether or not the copy added it: each path whose narinfo
    /// the cache held, in order.
    #[must_use]
    pub fn written(&self, machine: &Name) -> Vec<StorePath> {
        let written = self.0.lock().written.clone().into_iter();
        let written = written.filter(|(writer, _)| writer == machine);
        written.map(|(_, path)| path).collect()
    }

    /// Returns each path in the store of `machine`.
    #[must_use]
    pub fn store(&self, machine: &Name) -> BTreeSet<StorePath> {
        let state = self.0.lock();
        state.stores.get(machine).cloned().unwrap_or_default()
    }

    /// Records that `path` refers to `references`. Its closure and its registration then contain
    /// them, and a copy adds them with it where the store lacks them.
    pub fn refer(&self, path: &StorePath, references: &[StorePath]) {
        let mut state = self.0.lock();
        state.references.insert(path.clone(), references.to_vec());
    }

    /// Registers the app of the flake `reference`, with its source in `source` and its build at
    /// `wasm`.
    pub(crate) fn app(&self, reference: &str, source: PathBuf, wasm: PathBuf) {
        let app = App { source, wasm };
        self.0.lock().apps.insert(reference.to_owned(), app);
    }

    /// Also realises the store of `machine` under `root`.
    pub(crate) fn root(&self, machine: &Name, root: PathBuf) {
        let mut state = self.0.lock();
        let stored: Vec<StorePath> = state
            .stores
            .get(machine)
            .map(|store| store.iter().cloned().collect())
            .unwrap_or_default();
        for path in &stored {
            realise(&state, &root, path);
        }
        let roots = state.roots.entry(machine.clone()).or_default();
        if !roots.contains(&root) {
            roots.push(root);
        }
    }

    /// Adds `paths` to the store of `machine`, realised under each of its roots.
    pub(crate) fn add(&self, machine: &Name, paths: impl IntoIterator<Item = StorePath>) {
        let mut state = self.0.lock();
        add(&mut state, machine, paths);
    }

    /// Empties the store of `machine` and forgets its roots, as for a recreated machine.
    pub(crate) fn forget(&self, machine: &Name) {
        let mut state = self.0.lock();
        state.stores.remove(machine);
        state.roots.remove(machine);
    }

    /// Returns the system of the image that the machine of `host` is created from, and adds it to
    /// the machine's store.
    pub(crate) fn image(&self, host: &Name) -> StorePath {
        let system = path(&format!("system-{host}-0"));
        let mut state = self.0.lock();
        state.contents.insert(system.clone(), Content::System);
        add(&mut state, host, [system.clone()]);
        system
    }

    /// Returns the output of `#locket` for the locket's directory, or nix's error for an app with
    /// no flake input or whose input is not a known flake.
    ///
    /// # Panics
    ///
    /// Panics if `flake.lock` is not valid JSON.
    fn printed(&self) -> Result<Printed, Output> {
        let (files, locket) = {
            let state = self.0.lock();
            (state.files.clone(), state.locket.clone().expect("a locket"))
        };
        let inputs = inputs(&files);
        let mut evaluated = BTreeMap::new();
        let builders: BTreeSet<Platform> = (locket.hosts.values())
            .filter(|host| host.roles.contains(&Role::Builder))
            .flat_map(|host| host.builds.iter().copied())
            .collect();
        // The host that serves the relay: lib.nix's `relayerOf`, the first edge that runs NixOS.
        let relayer = (locket.relay.as_ref()).and_then(|_| {
            let relays = |(_, host): &(&Name, &manifest::Host)| {
                host.roles.contains(&Role::Edge) && Class::from(host.platform) == Class::Nixos
            };
            locket
                .hosts
                .iter()
                .find(relays)
                .map(|(name, _)| name.clone())
        });
        for (name, host) in &locket.hosts {
            let mut state = self.0.lock();
            let mut evaluation = evaluation(&mut state, name, host.platform).clone();
            instantiate(&mut state, &evaluation.system);
            // The relay's passthrough, as `relay.nix` serves it.
            if let Some(relay) = locket
                .relay
                .clone()
                .filter(|_| relayer.as_ref() == Some(name))
            {
                let forward = schema::test::RELAYING;
                evaluation
                    .serve
                    .insert(relay, BTreeMap::from([(443, forward)]));
            }
            // Each guest's credential, at the path lib.nix's `credentialOf` names.
            let guests = (locket.hosts.iter()).filter(|(_, guest)| {
                guest
                    .guest
                    .as_ref()
                    .is_some_and(|guest| &guest.host == name)
            });
            evaluation.credentials = guests
                .map(|(guest, _)| (guest.clone(), format!("{guest}.cred")))
                .collect();
            evaluated.insert(name.clone(), evaluation);
        }
        let mut apps = BTreeMap::new();
        for app in locket.apps.keys() {
            let Some(reference) = inputs.get(app.as_str()) else {
                let message = format!("error: no flake input `{app}` for the app `{app}`");
                return Err(Output::failed(&message, 1));
            };
            let Some(flake) = self.0.lock().apps.get(reference).cloned() else {
                return Err(unknown(reference));
            };
            let name = reference.rsplit(['/', ':']).next().unwrap_or(reference);
            let source = path(&format!("source-{name}"));
            self.0
                .lock()
                .contents
                .insert(source.clone(), Content::Source(flake.source));
            let packages = builders.iter().map(|platform| {
                let built = self.built(reference, *platform);
                let system = System {
                    path: built.path,
                    derivation: built.derivation.path,
                };
                (*platform, system)
            });
            let packages = packages.collect();
            apps.insert(app.clone(), Input { source, packages });
        }
        let name = locket.name.clone();
        Ok(Printed {
            hosts: BTreeMap::from([(name.clone(), evaluated)]),
            apps: BTreeMap::from([(name.clone(), apps)]),
            lockets: BTreeMap::from([(name, locket)]),
        })
    }

    /// Returns the build of the app of `reference` on `platform`, as an evaluation computes it.
    fn built(&self, reference: &str, platform: Platform) -> Built {
        let name = reference.rsplit(['/', ':']).next().unwrap_or(reference);
        let built = schema::test::built(name, platform);
        let mut state = self.0.lock();
        if let Some(app) = state.apps.get(reference).cloned() {
            state
                .contents
                .insert(built.path.clone(), Content::App(app.wasm));
            state
                .contents
                .insert(built.derivation.path.clone(), Content::Derivation);
            state
                .outputs
                .insert(built.derivation.path.clone(), built.path.clone());
        }
        built
    }

    /// Runs `nix` with `words` on `machine`, for a kernel whose files are under `root`. The
    /// modelled invocations, each after nix's global options, are `eval --json` on the locket's
    /// flake, `build --no-link` on a derivation's outputs or on an image, and `copy --from` a
    /// binary cache in a directory. Any other invocation exits unsuccessfully.
    pub(crate) async fn nix(&self, machine: &Name, root: &Path, words: &[&str]) -> Output {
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
            _ => Output::failed("error: an invocation of nix not modelled", 1),
        }
    }

    /// Evaluates `installable` as `nix eval --json` does. The supported attributes are `locket`
    /// of the locket's flake and its `lockets`. An evaluation fetches each app's source and
    /// instantiates each derivation into the store of `machine`.
    fn eval(&self, machine: &Name, installable: &str) -> Output {
        let Some((flake, attribute)) = installable.split_once('#') else {
            return unknown(installable);
        };
        if self.0.lock().files.as_path() != Path::new(flake) {
            return unknown(flake);
        }
        let printed = match self.printed() {
            Ok(printed) => printed,
            Err(failed) => return failed,
        };
        let json = match attribute {
            "locket" => serde_json::to_string(&printed),
            "locket.lockets" => serde_json::to_string(&printed.lockets),
            _ => return unprovided(flake, attribute),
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
        self.add(machine, derivations.chain(fetched).collect::<Vec<_>>());
        Output::ok(json.expect("what nix prints is JSON"))
    }

    /// Realises `installable` as `nix build --no-link` does, printing its output if `printing` is
    /// true. `installable` is either the image of a platform declared by the locket's flake, or
    /// the outputs of a derivation, as `<derivation>^*` or `^out`.
    async fn realise(&self, machine: &Name, installable: &str, printing: bool) -> Output {
        if let Some((flake, attribute)) = installable.split_once('#') {
            if self.0.lock().files.as_path() != Path::new(flake) {
                return unknown(flake);
            }
            let platform = (attribute.strip_prefix("packages."))
                .and_then(|image| image.strip_suffix(".image"))
                .and_then(|platform| platform.parse().ok());
            let Some(platform) = platform else {
                return unprovided(flake, attribute);
            };
            let image = path(&format!("image-{platform}"));
            self.0
                .lock()
                .contents
                .insert(image.clone(), Content::Image(platform));
            self.add(machine, [image.clone()]);
            return Output::ok(printed(printing, &image));
        }
        let derivation = (installable.strip_suffix("^*"))
            .or_else(|| installable.strip_suffix("^out"))
            .filter(|derivation| derivation.ends_with(".drv"));
        let Some(derivation) = derivation.and_then(|derivation| derivation.parse().ok()) else {
            return Output::failed(&format!("error: '{installable}' is no installable"), 1);
        };
        self.build(machine, &derivation, printing).await
    }

    /// Builds `derivation` in the store of `machine`, after paused builds are released.
    async fn build(&self, machine: &Name, derivation: &StorePath, printing: bool) -> Output {
        let waiting = {
            let mut state = self.0.lock();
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
        let mut state = self.0.lock();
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
                return Output::failed(&format!("@nix {error}\n"), 1);
            }
        };
        add(&mut state, machine, [output.clone()]);
        Output::ok(printed(printing, &output))
    }

    /// Runs `nix-store` with `words` on `machine`.
    pub(crate) fn nix_store(&self, machine: &Name, words: &[&str]) -> Output {
        let words = match words {
            ["--log-format", _, words @ ..] => words,
            words => words,
        };
        let paths = |words: &[&str]| -> Vec<StorePath> {
            words
                .iter()
                .map(|word| word.parse().expect("nix-store is given store paths"))
                .collect()
        };
        let lines = |paths: &[StorePath]| -> String {
            paths.iter().map(|path| format!("{path}\n")).collect()
        };
        let invalid =
            |path: &StorePath| Output::failed(&format!("error: path '{path}' is not valid"), 1);
        match words {
            ["--query", "--requisites", asked @ ..] => {
                let asked = paths(asked);
                if let Some(path) = asked.iter().find(|path| !self.holds(machine, path)) {
                    return invalid(path);
                }
                Output::ok(lines(&self.closure(&asked)))
            }
            ["--check-validity", "--print-invalid", asked @ ..] => {
                let invalid: Vec<StorePath> = paths(asked)
                    .into_iter()
                    .filter(|path| !self.holds(machine, path))
                    .collect();
                Output::ok(lines(&invalid))
            }
            ["--realise", "--ignore-unknown", asked @ ..] => {
                let valid: Vec<StorePath> = paths(asked)
                    .into_iter()
                    .filter(|path| self.holds(machine, path))
                    .collect();
                Output::ok(lines(&valid))
            }
            ["--realise", "--add-root", link, rooted @ ..] => {
                let rooted = paths(rooted);
                if let Some(path) = rooted.iter().find(|path| !self.holds(machine, path)) {
                    return invalid(path);
                }
                self.link(machine, link, &rooted);
                Output::ok(lines(&rooted))
            }
            ["--dump-db", registered @ ..] => {
                let mut registered = paths(registered);
                if let Some(path) = registered.iter().find(|path| !self.holds(machine, path)) {
                    return invalid(path);
                }
                registered.sort();
                registered.dedup();
                Output::ok(
                    registered
                        .iter()
                        .map(|path| self.registration(path))
                        .collect::<String>(),
                )
            }
            ["--dump", dumped] => {
                let [dumped] = <[StorePath; 1]>::try_from(paths(&[dumped])).expect("one path");
                if !self.holds(machine, &dumped) {
                    return invalid(&dumped);
                }
                Output::ok(nar(&dumped))
            }
            _ => Output::failed("error: unknown operation", 1),
        }
    }

    /// Returns the closure of `paths`. Each path appears once, after the paths it refers to.
    fn closure(&self, paths: &[StorePath]) -> Vec<StorePath> {
        let state = self.0.lock();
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
    fn link(&self, machine: &Name, link: &str, paths: &[StorePath]) {
        let roots = self
            .0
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
                let parent = file.parent().expect("a link has a directory");
                std::fs::create_dir_all(parent).expect("the link's directory is created");
                drop(std::fs::remove_file(&file));
                std::os::unix::fs::symlink(path.as_str(), &file).expect("the root is linked");
            }
        }
    }

    /// Returns the registration of `path`, as `nix-store --dump-db` prints it: the path, the
    /// SHA-256 of its NAR in hexadecimal, the NAR's size, its derivation, and its references.
    fn registration(&self, path: &StorePath) -> String {
        let state = self.0.lock();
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
    fn copy(&self, machine: &Name, root: &Path, url: &str, words: &[&str]) -> Output {
        let (trusted, copied) = match words {
            ["--option", "trusted-public-keys", keys, copied @ ..] => {
                let keys = keys.split_whitespace().map(str::parse::<CacheKey>);
                match keys.collect::<Result<Vec<_>, _>>() {
                    Ok(keys) => (keys, copied),
                    Err(_) => return Output::failed("error: invalid public key", 1),
                }
            }
            _ => return Output::failed("error: an invocation of nix not modelled", 1),
        };
        let mut state = self.0.lock();
        let Some(directory) = url.strip_prefix("file://") else {
            return Output::failed(&format!("error: no binary cache at '{url}'"), 1);
        };
        let cache = root.join(directory.trim_start_matches('/'));
        let written = narinfos(&cache).into_iter();
        state
            .written
            .extend(written.map(|path| (machine.clone(), path)));
        if state.unanswered.contains(machine) {
            let socket = "/nix/var/nix/daemon-socket/socket";
            return Output::failed(&format!("error: cannot connect to socket at '{socket}'"), 1);
        }
        let mut pending: Vec<StorePath> = (copied.iter())
            .map(|path| path.parse().expect("nix copy is given store paths"))
            .collect();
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
                Err(refused) => return Output::failed(&refused, 1),
            }
            adding.push(path);
        }
        let copies = adding.iter().map(|path| (machine.clone(), path.clone()));
        state.copied.extend(copies);
        add(&mut state, machine, adding);
        Output::ok(Vec::new())
    }

    /// Returns the platform of `host` in the locket's file, or `None` if it has no such host.
    pub(crate) fn configured(&self, host: &Name) -> Option<Platform> {
        let state = self.0.lock();
        let hosts = state.locket.as_ref().map(|locket| &locket.hosts);
        hosts.and_then(|hosts| Some(hosts.get(host)?.platform))
    }

    /// Returns the platform of `host` in the locket's file.
    fn platform(&self, host: &Name) -> Platform {
        let platform = self.configured(host);
        platform.unwrap_or_else(|| panic!("the locket has no host `{host}`"))
    }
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

/// Returns the system of `host` at `generation`.
fn system(host: &Name, generation: u32) -> System {
    System {
        path: path(&format!("system-{host}-{generation}")),
        derivation: path(&format!("system-{host}-{generation}.drv")),
    }
}

/// Returns the evaluation of `host` on `platform`, as declared or as edited by a test.
fn evaluation<'a>(state: &'a mut State, host: &Name, platform: Platform) -> &'a mut Evaluation {
    let generation = *state.generations.entry(host.clone()).or_insert(1);
    state
        .evaluations
        .entry(host.clone())
        .or_insert_with(|| Evaluation {
            system: system(host, generation),
            platform,
            hostnames: BTreeMap::new(),
            serve: BTreeMap::new(),
            egress: BTreeMap::new(),
            secrets: BTreeMap::new(),
            derived: BTreeMap::new(),
            buckets: BTreeMap::new(),
            credentials: BTreeMap::new(),
            firewall: Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        })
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
fn add(state: &mut State, machine: &Name, paths: impl IntoIterator<Item = StorePath>) {
    let roots = state.roots.get(machine).cloned().unwrap_or_default();
    for path in paths {
        for root in &roots {
            realise(state, root, &path);
        }
        state
            .stores
            .entry(machine.clone())
            .or_default()
            .insert(path);
    }
}

/// Writes the files of `path` under `root`.
///
/// # Panics
///
/// Panics if a file cannot be written.
fn realise(state: &State, root: &Path, path: &StorePath) {
    let directory = root.join(path.as_str().trim_start_matches('/'));
    let written = match state.contents.get(path) {
        Some(Content::System) => {
            let kernel = state.kernels.get(path).map_or(KERNEL, String::as_str);
            let bootspec = json!({ "org.nixos.bootspec.v1": {
                "kernel": format!("/nix/store/{kernel}/bzImage"),
                "initrd": "/nix/store/b-initrd/initrd",
                "kernelParams": ["console=ttyS0"],
            }});
            std::fs::create_dir_all(directory.join("etc"))
                .and_then(|()| std::fs::write(directory.join("boot.json"), bootspec.to_string()))
                .and_then(|()| {
                    std::fs::write(directory.join("etc/fstab"), "none / tmpfs mode=0755 0 0\n")
                })
        }
        Some(Content::App(wasm)) => std::fs::create_dir_all(&directory)
            .and_then(|()| symlink(wasm, &directory.join(schema::declaration::WASM))),
        Some(Content::Source(source)) => {
            let parent = directory.parent().expect("a store path has a parent");
            std::fs::create_dir_all(parent).and_then(|()| symlink(source, &directory))
        }
        Some(Content::Image(platform)) => std::fs::create_dir_all(&directory).and_then(|()| {
            let disk = crate::vendors::frame(&crate::vendors::disk());
            std::fs::write(directory.join(format!("base-{platform}.raw.zst")), disk)
        }),
        Some(Content::Derivation) | None => Ok(()),
    };
    written.unwrap_or_else(|error| panic!("`{path}` is not realised: {error}"));
}

/// Links `link` to `target`, unless `link` already exists.
pub(crate) fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    match std::os::unix::fs::symlink(target, link) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    }
}

/// The lock file of the locket's flake.
const LOCK: &str = "flake.lock";

/// Returns the flake that `flake.lock` in `files` locks each input of the locket's flake to, as
/// `github:<owner>/<repo>`, keyed by the input's name.
///
/// # Panics
///
/// Panics if `flake.lock` exists and is not valid JSON.
fn inputs(files: &Path) -> BTreeMap<String, String> {
    let lock = read(files);
    let nodes = &lock["nodes"];
    let inputs = nodes["root"]["inputs"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let inputs = inputs.into_iter().filter_map(|(input, node)| {
        let locked = &nodes[node.as_str()?]["locked"];
        let reference = format!(
            "github:{}/{}",
            locked["owner"].as_str()?,
            locked["repo"].as_str()?
        );
        Some((input, reference))
    });
    inputs.collect()
}

/// Locks the input `input` of the locket's flake in `files` to the flake `reference`, of the form
/// `github:<owner>/<repo>`, in its `flake.lock`, as `nix flake update` does.
///
/// # Panics
///
/// Panics if `reference` is not of that form, or `flake.lock` cannot be read or written.
pub(crate) fn lock(files: &Path, input: &str, reference: &str) {
    let (owner, repo) = (reference.strip_prefix("github:"))
        .and_then(|reference| reference.split_once('/'))
        .unwrap_or_else(|| panic!("`{reference}` is not `github:<owner>/<repo>`"));
    let mut lock = read(files);
    lock["version"] = json!(7);
    lock["root"] = json!("root");
    lock["nodes"]["root"]["inputs"][input] = json!(input);
    lock["nodes"][input] = json!({
        "locked": { "type": "github", "owner": owner, "repo": repo, "rev": "0c7ydlc" },
        "original": { "type": "github", "owner": owner, "repo": repo },
    });
    let text = serde_json::to_string_pretty(&lock).expect("a lock file is JSON");
    std::fs::write(files.join(LOCK), text).expect("`flake.lock` is written");
}

/// Returns the JSON of `flake.lock` in `files`, or `null` if it does not exist.
///
/// # Panics
///
/// Panics if `flake.lock` exists and is not valid JSON.
fn read(files: &Path) -> serde_json::Value {
    match std::fs::read_to_string(files.join(LOCK)) {
        Ok(text) => serde_json::from_str(&text).expect("`flake.lock` is JSON"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Value::Null,
        Err(error) => panic!("`flake.lock` does not read: {error}"),
    }
}
