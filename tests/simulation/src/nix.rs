//! [`Nix`]: an in-memory nix, run by every host and by the command.
//!
//! It evaluates the locket's directory to what its [`Files`] evaluate to, and builds the file of it that the
//! command reads ([`Printed`], serialized in the form `manifest` reads). Each machine has a store of paths:
//! - an evaluation instantiates derivations in the store of the machine that evaluates;
//! - a build realises a derivation that is in the store;
//! - `nix store sign` signs the closure of a path, what it refers to ([`Nix::refer`]) with it;
//! - a copy adds paths from the store of another machine ([`serve`](crate::serve));
//! - `nix build --out-link` links a root under the machine's roots;
//! - nothing is substituted.
//!
//! Each path in a store is realised under each root of the machine: a system's bootspec, fstab and
//! components, each with its file and its package.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use kernel::{Component, DIRECTORY, WASM};
use manifest::{Locket, Printed};
use parking_lot::Mutex;
use schema::Name;
use schema::declaration::{Platform, System};
use schema::nix::{Boots, PublicKey, StorePath};
use serde_json::json;

use crate::programs::Output;
use crate::serve::Info;

/// Returns what a system boots whose Linux is that of the images.
#[must_use]
pub fn boots() -> Boots {
    Boots {
        kernel: Some("/nix/store/a-linux/bzImage".to_owned()),
        initrd: Some("/nix/store/b-initrd/initrd".to_owned()),
        kernel_params: vec!["console=ttyS0".to_owned()],
        fstab: "none / tmpfs mode=0755 0 0\n".to_owned(),
    }
}

const BASE32: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

#[derive(Debug, Clone)]
enum Content {
    System(BTreeMap<Name, File>),
    Derivation,
}

/// The file of a component in a system.
#[derive(Debug, Clone)]
struct File {
    path: StorePath,
    component: Component,
    /// The WebAssembly in its package.
    wasm: PathBuf,
}

/// The files of the locket's directory, as nix evaluates them.
pub trait Files: Send + Sync {
    fn locket(&self) -> Locket;

    fn printed(&self) -> Result<Printed, String>;

    /// Returns the component whose file is `file`, and the WebAssembly in its package.
    fn component(&self, file: &StorePath) -> (Component, PathBuf);

    /// Returns the file of each component in the image of `host`.
    fn image(&self, host: &Name) -> BTreeMap<Name, StorePath>;
}

#[derive(Debug, Default)]
struct State {
    contents: BTreeMap<StorePath, Content>,
    outputs: BTreeMap<StorePath, StorePath>,
    stores: BTreeMap<Name, BTreeSet<StorePath>>,
    roots: BTreeMap<Name, Vec<PathBuf>>,
    builds: Vec<(Name, StorePath)>,
    failing: BTreeSet<StorePath>,
    /// The derivations whose records in the stores lack that their contents determine them.
    unaddressed: BTreeSet<StorePath>,
    /// The public key of each key that signed a path in a machine's store, as nix writes it.
    signers: BTreeMap<(Name, StorePath), BTreeSet<String>>,
    /// What each system boots, if it is not what the images do ([`boots`]).
    boots: BTreeMap<StorePath, Boots>,
    /// The format of the release of locket that each system runs, if it is not that of the images.
    formats: BTreeMap<StorePath, u32>,
    references: BTreeMap<StorePath, Vec<StorePath>>,
}

/// An in-memory nix.
#[derive(Clone)]
pub struct Nix {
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
    /// Creates a nix that evaluates the locket's directory `directory`, an absolute path, to what
    /// `files` evaluate to.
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

    fn register(&self, printed: &Printed) {
        for evaluation in printed.hosts.values() {
            let System { path, derivation } = evaluation.system.clone();
            let system = self.system(evaluation.components.clone());
            let mut state = self.state.lock();
            state.contents.insert(path.clone(), system);
            (state.contents).insert(derivation.clone(), Content::Derivation);
            state.outputs.insert(derivation, path);
        }
    }

    /// Returns a system that has `components`, each with its file.
    fn system(&self, components: BTreeMap<Name, StorePath>) -> Content {
        let components = components.into_iter().map(|(name, path)| {
            let (component, wasm) = self.files.component(&path);
            let file = File {
                path,
                component,
                wasm,
            };
            (name, file)
        });
        Content::System(components.collect())
    }

    /// Sets `boots` as what the system `path` boots, so that a switch to it from a system that boots
    /// something else restarts the host.
    pub fn boot(&self, path: &StorePath, boots: Boots) {
        self.state.lock().boots.insert(path.clone(), boots);
    }

    /// Sets `format` as that of the release of locket that the system `path` runs
    /// ([`Parts::format`](crate::Parts::format) if none is set).
    pub fn bring(&self, path: &StorePath, format: u32) {
        self.state.lock().formats.insert(path.clone(), format);
    }

    pub(crate) fn format(&self, path: &StorePath) -> Option<u32> {
        self.state.lock().formats.get(path).copied()
    }

    /// Makes each build of `derivation` fail and write nix's final lines.
    pub fn fail(&self, derivation: &StorePath) {
        self.state.lock().failing.insert(derivation.clone());
    }

    /// Makes each store's record of `derivation` lack its content address, as the record of an imported
    /// path (`nix-store --import`) does, or, if `addressed`, have it.
    pub fn address(&self, derivation: &StorePath, addressed: bool) {
        let mut state = self.state.lock();
        match addressed {
            true => state.unaddressed.remove(derivation),
            false => state.unaddressed.insert(derivation.clone()),
        };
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

    /// Returns each path in the store of `machine`.
    #[must_use]
    pub fn store(&self, machine: &Name) -> BTreeSet<StorePath> {
        let state = self.state.lock();
        state.stores.get(machine).cloned().unwrap_or_default()
    }

    /// Adds the path of `info` to the store of `machine`, as a copy that has received it does.
    pub(crate) fn copy(&self, machine: &Name, info: Info) -> io::Result<()> {
        let Info { path, signers, .. } = info;
        let mut state = self.state.lock();
        state
            .signers
            .insert((machine.clone(), path.clone()), signers);
        add(&mut state, machine, [path])
    }

    /// Records that `path` refers to `references`.
    pub fn refer(&self, path: &StorePath, references: &[StorePath]) {
        let mut state = self.state.lock();
        state.references.insert(path.clone(), references.to_vec());
    }

    /// Also realises the store of `machine` under `root`.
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
    pub fn add(
        &self,
        machine: &Name,
        paths: impl IntoIterator<Item = StorePath>,
    ) -> io::Result<()> {
        let mut state = self.state.lock();
        add(&mut state, machine, paths)
    }

    pub(crate) fn forget(&self, machine: &Name) {
        let mut state = self.state.lock();
        state.stores.remove(machine);
        state.roots.remove(machine);
        state.signers.retain(|(signer, _), _| signer != machine);
    }

    /// Returns the system of the image that the machine of `host` is created from, and puts it in
    /// the machine's store, which is realised once the host starts ([`Nix::root`]).
    pub(crate) fn booted(&self, host: &Name) -> StorePath {
        let system = path(&format!("system-{host}-0"));
        let content = self.system(self.files.image(host));
        let mut state = self.state.lock();
        state.contents.insert(system.clone(), content);
        let store = state.stores.entry(host.clone()).or_default();
        store.insert(system.clone());
        system
    }

    pub(crate) async fn nix(
        &self,
        machine: &Name,
        directory: Option<&Path>,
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
            ["build", "--no-link", "--print-out-paths", installable] => {
                match installable.split_once("#.") {
                    Some((flake, attribute)) => self.evaluate(machine, flake, attribute),
                    None => self.realise(machine, installable),
                }
            }
            ["build", "--out-link", link, path] => self.root_at(machine, link, path),
            ["flake", "init", "--template", template] => {
                let directory = directory.expect("the command says where");
                init(template, directory)
            }
            [
                "store",
                "sign",
                "--key-file",
                "/dev/stdin",
                "--recursive",
                path,
            ] => Ok(self.sign(machine, path, stdin)),
            _ => Ok(unmodelled("nix", words)),
        }
    }

    /// Evaluates the derivation `attribute` of `flake`, and builds it: a file of JSON.
    fn evaluate(&self, machine: &Name, flake: &str, attribute: &str) -> io::Result<Output> {
        if self.directory != Path::new(flake) {
            return Ok(unknown(flake));
        }
        let printed = match self.files.printed() {
            Ok(printed) => printed,
            Err(error) => return Ok(Output::failed(&error, 1)),
        };
        self.register(&printed);
        let built = attribute.strip_prefix("legacyPackages.");
        let json = match built.and_then(|built| built.split_once('.')) {
            Some((_, "printed")) => serde_json::to_vec(&printed),
            Some((_, "printed.locket")) => serde_json::to_vec(&printed.locket),
            _ => return Ok(unprovided(flake, attribute)),
        };
        let json = json.expect("what nix writes is JSON");
        let derivations = printed
            .hosts
            .values()
            .map(|evaluation| evaluation.system.derivation.clone());
        self.add(machine, derivations.collect::<Vec<_>>())?;
        let digest = digest(&SHA256, &json);
        let digest: String = digest.as_ref()[..4]
            .iter()
            .map(|it| format!("{it:02x}"))
            .collect();
        let written = path(&format!("{digest}-locket.json"));
        let roots = self.state.lock().roots.get(machine).cloned();
        for root in roots.unwrap_or_default() {
            let file = below(&root, &written);
            fs_err::create_dir_all(file.parent().expect("the store"))?;
            fs_err::write(file, &json)?;
        }
        Ok(Output::ok(format!("{written}\n")))
    }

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

    fn realise(&self, machine: &Name, installable: &str) -> io::Result<Output> {
        let derivation = (installable.strip_suffix("^*"))
            .or_else(|| installable.strip_suffix("^out"))
            .filter(|derivation| derivation.ends_with(".drv"));
        let Some(derivation) = derivation.and_then(|derivation| derivation.parse().ok()) else {
            let message = format!("error: '{installable}' is no installable");
            return Ok(Output::failed(&message, 1));
        };
        self.build(machine, &derivation)
    }

    fn build(&self, machine: &Name, derivation: &StorePath) -> io::Result<Output> {
        let mut state = self.state.lock();
        if let Some(output) = state.outputs.get(derivation)
            && let Some(store) = state.stores.get(machine)
            && store.contains(output)
        {
            return Ok(Output::ok(format!("{output}\n")));
        }
        state.builds.push((machine.clone(), derivation.clone()));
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
        add(
            &mut state,
            machine,
            references.into_iter().chain([output.clone()]),
        )?;
        Ok(Output::ok(format!("{output}\n")))
    }

    pub(crate) fn nix_store(&self, machine: &Name, words: &[&str]) -> Output {
        let words = match words {
            ["--log-format", _, words @ ..] => words,
            words => words,
        };
        let ["--check-validity", "--print-invalid", words @ ..] = words else {
            return unmodelled("nix-store", words);
        };
        match store_paths(words) {
            Ok(paths) => {
                let invalid = paths.iter().filter(|path| !self.holds(machine, path));
                Output::ok(invalid.map(|path| format!("{path}\n")).collect::<String>())
            }
            Err(failed) => failed,
        }
    }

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
            let addressed =
                matches!(content, Some(Content::Derivation)) && !state.unaddressed.contains(&path);
            let signers = state.signers.get(&(machine.clone(), path.clone()));
            Info {
                signers: signers.cloned().unwrap_or_default(),
                addressed,
                path,
            }
        };
        closure.into_iter().map(info).collect()
    }

    /// Under each root of `machine`, links `link` to `path`, as `nix build --out-link` makes a root
    /// of the garbage collector for a path in the store, a derivation as it is.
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

    pub(crate) fn configured(&self, host: &Name) -> Option<Platform> {
        Some(self.locket().hosts.get(host)?.platform)
    }
}

fn store_paths(words: &[&str]) -> Result<Vec<StorePath>, Output> {
    let parsed = words.iter().map(|word| {
        let invalid =
            |_| Output::failed(&format!("error: path '{word}' is not in the Nix store"), 1);
        word.parse().map_err(invalid)
    });
    parsed.collect()
}

/// Writes the template of locket's flake that `reference` names to `directory`.
fn init(reference: &str, directory: &Path) -> io::Result<Output> {
    let Some((_, name)) = reference.split_once('#') else {
        return Ok(unknown(reference));
    };
    let templates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nix/templates");
    copy(&templates.join(name), directory)?;
    Ok(Output::ok(Vec::new()))
}

/// Copies what the directory `from` holds into the directory `to`.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    for entry in fs_err::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs_err::create_dir_all(&to)?;
            copy(&entry.path(), &to)?;
        } else {
            fs_err::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn unmodelled(program: &str, words: &[&str]) -> Output {
    let error = format!("error: not modelled: {program} {}", words.join(" "));
    Output::failed(&error, 1)
}

fn path(name: &str) -> StorePath {
    let digest = digest(&SHA256, name.as_bytes());
    let digest: String = (digest.as_ref().iter())
        .map(|byte| char::from(BASE32[usize::from(byte % 32)]))
        .collect();
    let path = format!("/nix/store/{digest}-{name}").parse();
    path.expect("a digest of nix's base-32 alphabet and a name of the stand-in are a store path")
}

fn unknown(reference: &str) -> Output {
    Output::failed(&format!("error: cannot find flake '{reference}'"), 1)
}

fn unprovided(flake: &str, attribute: &str) -> Output {
    let message = format!("error: flake '{flake}' does not provide attribute '{attribute}'");
    Output::failed(&message, 1)
}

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

fn realise(state: &State, root: &Path, path: &StorePath) -> io::Result<()> {
    let directory = below(root, path);
    match state.contents.get(path) {
        Some(Content::System(components)) => {
            let boots = state.boots.get(path).cloned().unwrap_or_else(boots);
            let bootspec = json!({ "org.nixos.bootspec.v1": {
                "kernel": boots.kernel,
                "initrd": boots.initrd,
                "kernelParams": boots.kernel_params,
            } });
            fs_err::create_dir_all(directory.join(DIRECTORY))?;
            fs_err::write(directory.join("boot.json"), bootspec.to_string())?;
            fs_err::write(directory.join("etc/fstab"), boots.fstab)?;
            for (name, file) in components {
                let link = directory.join(DIRECTORY).join(format!("{name}.json"));
                symlink(&install(root, file)?, &link)?;
            }
            Ok(())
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

/// Writes the component's `file` and its package below `root`, and returns where the file is.
fn install(root: &Path, file: &File) -> io::Result<PathBuf> {
    let package = file.component.package.strip_prefix("/");
    let package = root.join(package.expect("a package's path is absolute"));
    fs_err::create_dir_all(&package)?;
    symlink(&file.wasm, &package.join(WASM))?;
    let written = below(root, &file.path);
    fs_err::write(&written, serde_json::to_vec(&file.component)?)?;
    Ok(written)
}

/// Returns where `path` is on the machine whose files are in `root`.
pub(crate) fn below(root: &Path, path: &StorePath) -> PathBuf {
    root.join(path.as_str().trim_start_matches('/'))
}

pub(crate) fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    match fs_err::os::unix::fs::symlink(target, link) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    }
}
