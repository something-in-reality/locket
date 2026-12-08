//! `deploy`: evaluates the locket's files and publishes the declaration.
//!
//! It runs in an operator's `locket` process, which sends it `locket:deploy@1`'s three requests
//! in order. Its settings name the paths it reads, each granted to it:
//!
//! | Setting | Names |
//! |---|---|
//! | `directory` | The locket's directory: `locket.toml`, its flake, `modules/`, `accounts/` |
//! | `key` | The key file, the root seed |
//! | `components` | The directory of locket's own components: `<name>/component.wasm`, `<name>/world.wit` |
//! | `images` | The directory of the image of each platform, `<platform>.raw.zst` |
//!
//! An evaluation reads `locket.toml`, evaluates its hosts and components through the locket's
//! flake with `nix`, adds each derivation's closure and each of locket's own components to
//! `blob`, opens each secret, and derives the declaration. The resources are a pure function of
//! the declaration, the hosts' requirements and the machines as made.

mod declare;
mod evaluation;
mod resources;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use futures::join;
use identity::{Format as _, Report, Root, Sealed, Seed};
use locket::blob::{self, CHUNK};
use locket::declaration::{Platform, Source};
use locket::deploy::{Request, Response};
use locket::proc::{self, Child, Command, StreamReader, StreamResult};
use locket::{Blob, Client as _, Error, Hash, Principal, Result, config, nix};
use manifest::Manifest;
use world::World;

use crate::declare::Gathered;
use crate::evaluation::{Arguments, Evaluation};

locket::component! {
    "locket:deploy/handler" => handle,
}

/// The setting that names the locket's directory.
const DIRECTORY: &str = "directory";

/// The setting that names the key file.
const KEY: &str = "key";

/// The setting that names the directory of locket's own components.
const COMPONENTS: &str = "components";

/// The setting that names the directory of the images.
const IMAGES: &str = "images";

/// The media type of a component's WebAssembly.
const WASM: &str = "application/wasm";

/// The media type of an image: a raw disk compressed by zstd (RFC 8878).
const IMAGE: &str = "application/zstd";

/// Handles a request of `locket:deploy@1`.
async fn handle(_principal: Principal, request: Request) -> Result<Response> {
    match request {
        Request::Evaluate => evaluate().await,
        Request::Resources {
            declaration,
            requirements,
            machines,
        } => {
            let resources = resources::resources(&declaration, &requirements, &machines)
                .map_err(Error::Reject)?;
            Ok(Response::Resources {
                records: resources.records,
                buckets: resources.buckets,
            })
        }
        Request::Publish(declaration) => {
            Ok(Response::Published(WORLD.publish(&*declaration).await?))
        }
    }
}

/// Evaluates the locket's files: the declaration, the machines its hosts state, and what each
/// host requires.
async fn evaluate() -> Result<Response> {
    let directory = PathBuf::from(setting(DIRECTORY)?);
    let manifest = Manifest::parse(&text(&directory.join(Manifest::FILE))?)
        .map_err(|error| Error::Reject(error.to_string()))?;
    let key = setting(KEY)?;
    let root = Seed::<Root>::read(&key).map_err(|error| reject("failed to read the key", error))?;

    let arguments = Arguments::of(&manifest).map_err(Error::Reject)?;
    let output = run("nix", arguments.command(&directory.to_string_lossy())).await?;
    let evaluation: Evaluation = serde_json::from_slice(&output)
        .map_err(|error| reject("invalid evaluation of the locket's flake", error))?;

    let mut gathered = Gathered::default();
    let mut requirements = BTreeMap::new();
    let mut ports = BTreeMap::new();
    for (name, host) in &manifest.hosts {
        let Some(evaluated) = evaluation.hosts.get(name.as_str()) else {
            continue;
        };
        let system = export(&evaluated.system, host.platform).await?;
        gathered.systems.insert(name.to_string(), system);
        requirements.insert(name.to_string(), evaluated.requirements.requirements());
        ports.insert(name.to_string(), evaluated.requirements.ports());
    }
    for (name, component) in &manifest.components {
        let (source, world) = match &component.source {
            Some(_) => {
                let evaluated = evaluation
                    .components
                    .get(name.as_str())
                    .ok_or_else(|| Error::Reject(format!("`{name}` was not evaluated")))?;
                let platform = evaluation::builder(&manifest).ok_or_else(|| {
                    Error::Reject(format!("no host runs `{}`", evaluation::BUILDER))
                })?;
                let derivation = export(&evaluated.derivation, platform).await?;
                (Source::Derivation(derivation), evaluated.world.clone())
            }
            None => {
                let shipped = Path::new(&setting(COMPONENTS)?).join(name.as_str());
                let blob = add(&shipped.join("component.wasm"), WASM).await?;
                (Source::Blob(blob), text(&shipped.join("world.wit"))?)
            }
        };
        gathered
            .components
            .insert(name.to_string(), (source, world_of(name.as_str(), &world)?));
        for secret in &component.secrets {
            let file = manifest::secret(name, secret);
            let sealed = Sealed::decode(&read(&directory.join(&file))?)
                .map_err(|error| reject(format_args!("invalid sealed file `{file}`"), error))?;
            let plaintext = root
                .open(&[file.as_bytes()], &sealed)
                .map_err(|error| reject(format_args!("failed to open `{file}`"), error))?;
            gathered
                .secrets
                .insert((name.to_string(), secret.to_string()), plaintext);
        }
    }
    let declaration = declare::declaration(&manifest, &root, gathered)
        .map_err(|problems| Error::Reject(problems.join("; ")))?;

    let platforms: BTreeSet<Platform> = manifest
        .hosts
        .values()
        .filter(|host| host.machine.is_some())
        .map(|host| host.platform)
        .collect();
    let mut images = BTreeMap::new();
    for platform in platforms {
        let file = format!("{}.raw.zst", platform.as_str());
        images.insert(
            platform,
            add(&Path::new(&setting(IMAGES)?).join(file), IMAGE).await?,
        );
    }
    let machines = declare::machines(&manifest, &root, &declaration, &ports, &images)
        .map_err(Error::Reject)?;
    Ok(Response::Evaluated {
        declaration: Box::new(declaration),
        machines,
        requirements,
    })
}

/// Returns the world `text` states, of the component `name`.
fn world_of(name: &str, text: &str) -> Result<World> {
    World::parse(text).map_err(|error| reject(format_args!("invalid world of `{name}`"), error))
}

/// Returns the setting `name`.
fn setting(name: &str) -> Result<String> {
    config::get(name)?.ok_or_else(|| Error::Reject(format!("no setting `{name}`")))
}

/// Returns the contents of the file at `path`.
fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path)
        .map_err(|error| reject(format_args!("failed to read `{}`", path.display()), error))
}

/// Returns the text of the file at `path`.
fn text(path: &Path) -> Result<String> {
    String::from_utf8(read(path)?)
        .map_err(|error| reject(format_args!("invalid text in `{}`", path.display()), error))
}

/// Returns the rejection of `error`, after `context`.
fn reject(context: impl Display, error: impl std::error::Error) -> Error {
    Error::Reject(format!("{context}: {}", Report::new(error)))
}

/// Returns the blob of the file at `path`: the blob `blob` holds of its content, or else the
/// content added as `media_type`.
async fn add(path: &Path, media_type: &str) -> Result<Blob> {
    let open = || {
        File::open(path)
            .map_err(|error| reject(format_args!("failed to open `{}`", path.display()), error))
    };
    let mut hasher = blake3::Hasher::new();
    hasher
        .update_reader(open()?)
        .map_err(|error| reject(format_args!("failed to read `{}`", path.display()), error))?;
    let hash = Hash(*hasher.finalize().as_bytes());
    if let blob::Response::Stat(Some(held)) = WORLD.send(&blob::Request::Stat(hash)).await? {
        return Ok(held);
    }
    let mut file = open()?;
    let mut upload = Upload::begin().await?;
    loop {
        let mut chunk = Vec::with_capacity(CHUNK as usize);
        (&mut file)
            .take(u64::from(CHUNK))
            .read_to_end(&mut chunk)
            .map_err(|error| reject(format_args!("failed to read `{}`", path.display()), error))?;
        if chunk.is_empty() {
            return upload.commit(media_type).await;
        }
        upload.append(chunk).await?;
    }
}

/// An upload to `blob`, written at its end.
struct Upload {
    upload: u64,
    size: u64,
}

impl Upload {
    /// Begins an upload.
    async fn begin() -> Result<Upload> {
        match WORLD.send(&blob::Request::Begin).await? {
            blob::Response::Upload(upload) => Ok(Upload { upload, size: 0 }),
            _ => Err(unexpected()),
        }
    }

    /// Writes `bytes`, at most [`CHUNK`], at the upload's end.
    async fn append(&mut self, bytes: Vec<u8>) -> Result<()> {
        let request = blob::Request::Append {
            upload: self.upload,
            offset: self.size,
            bytes,
        };
        match WORLD.send(&request).await? {
            blob::Response::Size(size) => {
                self.size = size;
                Ok(())
            }
            _ => Err(unexpected()),
        }
    }

    /// Ends the upload: its content is a blob of `media_type`.
    async fn commit(self, media_type: &str) -> Result<Blob> {
        let request = blob::Request::Commit {
            upload: self.upload,
            media_type: media_type.into(),
        };
        match WORLD.send(&request).await? {
            blob::Response::Blob(blob) => Ok(blob),
            _ => Err(unexpected()),
        }
    }
}

/// Returns the error for a response of `blob` that does not answer the request sent.
fn unexpected() -> Error {
    Error::Reject("unexpected response of `blob`".into())
}

/// Adds the closure of the derivation at `path`, built on `platform`, to `blob`, as
/// `nix-store --export` writes it.
async fn export(path: &str, platform: Platform) -> Result<nix::Derivation> {
    let requisites = run(
        "nix-store",
        ["--query", "--requisites", path].map(String::from).into(),
    )
    .await?;
    let requisites = String::from_utf8(requisites)
        .map_err(|error| reject(format_args!("invalid requisites of `{path}`"), error))?;
    let arguments = std::iter::once("--export")
        .chain(requisites.lines())
        .map(String::from)
        .collect();
    let Child {
        mut stdout,
        stderr,
        status,
    } = spawn("nix-store", arguments).await?;
    let mut upload = Upload::begin().await?;
    let send = async {
        let mut chunk = Vec::with_capacity(CHUNK as usize);
        loop {
            let (result, read) = stdout.read(chunk).await;
            chunk = read;
            let ended = !matches!(result, StreamResult::Complete(_));
            if chunk.len() == CHUNK as usize || (ended && !chunk.is_empty()) {
                upload
                    .append(std::mem::replace(
                        &mut chunk,
                        Vec::with_capacity(CHUNK as usize),
                    ))
                    .await?;
            }
            if ended {
                return Ok::<(), Error>(());
            }
        }
    };
    let (sent, error) = join!(send, read_all(stderr));
    sent?;
    exited("nix-store --export", status.await, &error)?;
    let closure = upload.commit(nix::EXPORT).await?;
    Ok(nix::Derivation {
        path: path.into(),
        platform,
        closure,
    })
}

/// Runs `program` with `arguments` to its end, and returns its standard output.
async fn run(program: &str, arguments: Vec<String>) -> Result<Vec<u8>> {
    let Child {
        stdout,
        stderr,
        status,
    } = spawn(program, arguments).await?;
    let (output, error) = join!(read_all(stdout), read_all(stderr));
    exited(program, status.await, &error)?;
    Ok(output)
}

/// Returns why a program that exited with `status`, having written `stderr`, failed.
fn exited(program: &str, status: i32, stderr: &[u8]) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(stderr);
    Err(Error::Reject(format!(
        "`{program}` exited with status {status}: {}",
        stderr.trim()
    )))
}

/// Starts `program` with `arguments` and no input, through `locket:proc`.
async fn spawn(program: &str, arguments: Vec<String>) -> Result<Child> {
    let (input, stdin) = proc::stdin();
    drop(input);
    let command = Command {
        program: program.into(),
        arguments,
        environment: Vec::new(),
        directory: None,
    };
    proc::run(command, stdin).await
}

/// Reads `stream` to its end.
async fn read_all(mut stream: StreamReader<u8>) -> Vec<u8> {
    let mut all = Vec::new();
    loop {
        let (result, chunk) = stream.read(Vec::with_capacity(CHUNK as usize)).await;
        all.extend_from_slice(&chunk);
        if !matches!(result, StreamResult::Complete(_)) {
            return all;
        }
    }
}
