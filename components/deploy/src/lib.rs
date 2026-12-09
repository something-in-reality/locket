//! `deploy`: evaluates the locket's files through nix, and publishes what they need built.
//!
//! It exports `locket:deploy/deploy`. Its setting [`DIRECTORY`], which the `locket` command gives,
//! names the locket's directory, which its grant reads: `locket.toml`, and the flake whose output
//! `locket` the evaluation applies. Its setting [`PORT`] is the port of the host's cache.
//!
//! `evaluate` reads `locket.toml`, has nix name each WebAssembly component's directory in the
//! store ([`evaluation::COMPONENTS`]), reads each directory's world ([`world`]) and
//! `component.toml`, and has nix evaluate each host's system and each component's derivation
//! ([`evaluation::DERIVATIONS`]). It lists the locket's sealed files, and returns each secret a
//! host reads with the file that holds it ([`secrets`]), and the notes of the evaluation. Nothing it reads is outside the locket's directory and the store.
//!
//! `build` copies the closure of each derivation not yet published to the cache in one `nix copy`,
//! then publishes each on `locket:derivation@1`, conditional on its path holding no event. A
//! builder substitutes the derivation and every derivation it needs from the cache, and realises
//! what the cache lacks, so derivations are published in no order among themselves, each after
//! its closure is in the cache.

mod error;
pub mod evaluation;
pub mod secrets;
pub mod world;

use std::collections::{BTreeMap, BTreeSet};

use bindings::exports::locket::deploy::deploy as wit;
use locket::component::types;
use locket::filesystem::{directory, failed};
use locket::schema::declaration::{Platform, World};
use locket::schema::deploy::{Component, Evaluated, Host, Note, Requirements, Secret, SecretFile};
use locket::schema::nix::Derivation;
use locket::schema::provider::{Bucket, Kind, Ports, Record};
use locket::schema::setting::DIRECTORY;
use locket::{Topic, setting};
use manifest::Manifest;
use nix_store::cache::PORT;
use nix_store::{Cache, file, proc};
use serde::Serialize;
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, ErrorCode, OpenFlags, PathFlags,
};

pub use error::Error;

use crate::evaluation::{STORE, Stated};
use crate::world::{DEPS, Files};

/// The component: it exports `locket:deploy/deploy`.
struct Deploy;

impl wit::Guest for Deploy {
    async fn evaluate() -> Result<wit::Evaluated, types::Error> {
        let evaluated = evaluate().await.map_err(locket::schema::Error::from)?;
        Ok(evaluated.into())
    }

    async fn build(derivations: Vec<wit::Derivation>) -> Result<(), types::Error> {
        let derivations = derivations.into_iter().map(Derivation::try_from);
        let derivations = derivations.collect::<locket::schema::Result<Vec<_>>>()?;
        Ok(build(derivations)
            .await
            .map_err(locket::schema::Error::from)?)
    }
}

/// Evaluates the locket's files.
async fn evaluate() -> Result<Evaluated, Error> {
    let granted: String = setting(DIRECTORY)?;
    let manifest = file::read(&granted, Manifest::FILE).await?;
    let manifest = text(manifest, || format!("{granted}/{}", Manifest::FILE))?;
    let manifest: Manifest = manifest.parse().map_err(Error::Manifest)?;
    let sources = evaluation::sources(&manifest);
    let printed = eval(&granted, evaluation::COMPONENTS, &sources).await?;
    let store = directory(STORE)?;
    let mut stated = BTreeMap::new();
    for (name, path) in evaluation::directories(&printed)? {
        let read = state(&store, &name, &path).await?;
        stated.insert(name, read);
    }
    let arguments = evaluation::derivations(&manifest, &stated)?;
    let printed = eval(&granted, evaluation::DERIVATIONS, &arguments).await?;
    let files = sealed(&directory(&granted)?).await?;
    evaluation::evaluated(&manifest, &arguments, &printed, stated, &files)
}

/// Returns the sealed files of the locket whose directory is `locket`: each
/// `modules/<module>/<part>/secrets/<name>.secret`, `users/<user>/secrets/<name>.secret` and
/// `secrets/<component>/<name>.secret` that is a [`SecretFile`].
async fn sealed(locket: &Descriptor) -> Result<BTreeSet<SecretFile>, Error> {
    const ANY: &str = "*";
    let patterns: [&[&str]; 3] = [
        &["modules", ANY, ANY, SecretFile::SECRETS],
        &["users", ANY, SecretFile::SECRETS],
        &[SecretFile::SECRETS, ANY],
    ];
    let mut files = BTreeSet::new();
    for pattern in patterns {
        let mut pending: Vec<(String, &[&str])> = vec![(String::new(), pattern)];
        while let Some((path, rest)) = pending.pop() {
            let below = if path.is_empty() {
                None
            } else {
                match open(locket, &path).await? {
                    Some(below) => Some(below),
                    None => continue,
                }
            };
            let listed = below.as_ref().unwrap_or(locket);
            let at = |name: &str| {
                if path.is_empty() {
                    name.to_owned()
                } else {
                    format!("{path}/{name}")
                }
            };
            match rest {
                [] => {
                    for (name, kind) in entries(listed).await? {
                        let file = matches!(kind, DescriptorType::RegularFile)
                            .then(|| at(&name).parse::<SecretFile>().ok())
                            .flatten();
                        files.extend(file);
                    }
                }
                [ANY, rest @ ..] => {
                    for (name, kind) in entries(listed).await? {
                        if matches!(kind, DescriptorType::Directory) {
                            pending.push((at(&name), rest));
                        }
                    }
                }
                [named, rest @ ..] => pending.push((at(named), rest)),
            }
        }
    }
    Ok(files)
}

/// Runs nix to apply the function `function` of the flake in `directory` to `arguments`, and
/// returns what it prints.
async fn eval(
    directory: &str,
    function: &str,
    arguments: &impl Serialize,
) -> Result<Vec<u8>, Error> {
    let command = proc::nix(evaluation::command(directory, function, arguments));
    Ok(proc::output(command).await?)
}

/// Returns what the directory `path` of the store states of the component `name`.
async fn state(store: &Descriptor, name: &str, path: &str) -> Result<Stated, Error> {
    let at = |file: &str| format!("{STORE}/{path}/{file}");
    let directory = open(store, path)
        .await?
        .ok_or_else(|| Error::Missing(format!("{STORE}/{path}")))?;
    let world = world::world(&wit_files(&directory).await?).map_err(|message| Error::World {
        component: name.to_owned(),
        message,
    })?;
    let requirements = read(&directory, manifest::Requirements::FILE).await?;
    let text = text(requirements, || at(manifest::Requirements::FILE))?;
    let requirements = text.parse().map_err(|source| Error::Requirements {
        component: name.to_owned(),
        source,
    })?;
    Ok(Stated {
        world,
        requirements,
        text,
    })
}

/// Returns the error of reading `path`, which failed with `code`.
fn unread(path: &str, code: ErrorCode) -> Error {
    failed(&format!("read `{path}`"), code).into()
}

/// Opens the directory `path` of `directory`, each link followed; `None` where there is none.
async fn open(directory: &Descriptor, path: &str) -> Result<Option<Descriptor>, Error> {
    let opened = directory
        .open_at(
            PathFlags::SYMLINK_FOLLOW,
            path.to_owned(),
            OpenFlags::DIRECTORY,
            DescriptorFlags::READ,
        )
        .await;
    match opened {
        Ok(opened) => Ok(Some(opened)),
        Err(ErrorCode::NoEntry) => Ok(None),
        Err(code) => Err(unread(path, code)),
    }
}

/// Returns the bytes of the file `path` of `directory`, each link followed; `None` where there is
/// none.
async fn read(directory: &Descriptor, path: &str) -> Result<Option<Vec<u8>>, Error> {
    let opened = directory
        .open_at(
            PathFlags::SYMLINK_FOLLOW,
            path.to_owned(),
            OpenFlags::empty(),
            DescriptorFlags::READ,
        )
        .await;
    let file = match opened {
        Ok(file) => file,
        Err(ErrorCode::NoEntry) => return Ok(None),
        Err(code) => return Err(unread(path, code)),
    };
    let (content, end) = file.read_via_stream(0);
    let bytes = content.collect().await;
    end.await.map_err(|code| unread(path, code))?;
    Ok(Some(bytes))
}

/// Returns `bytes`, the file `path` names, as text.
///
/// # Errors
///
/// Returns [`Error::Missing`] where there is no file, and [`Error::Invalid`] where it is not
/// UTF-8.
fn text(bytes: Option<Vec<u8>>, path: impl FnOnce() -> String) -> Result<String, Error> {
    let bytes = bytes.ok_or_else(|| Error::Missing(path()))?;
    String::from_utf8(bytes).map_err(|error| Error::Invalid {
        what: "text",
        value: String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })
}

/// Returns each entry of `directory` by its name, and its type with each link followed.
async fn entries(directory: &Descriptor) -> Result<Vec<(String, DescriptorType)>, Error> {
    let (listed, end) = directory.read_directory();
    let listed = listed.collect().await;
    end.await.map_err(|code| unread(".", code))?;
    let mut entries = Vec::with_capacity(listed.len());
    for entry in listed {
        let stat = directory
            .stat_at(PathFlags::SYMLINK_FOLLOW, entry.name.clone())
            .await;
        let stat = stat.map_err(|code| unread(&entry.name, code))?;
        entries.push((entry.name, stat.type_));
    }
    Ok(entries)
}

/// Returns the WIT files of the package `directory` holds: its own `*.wit`, each `deps/*.wit`,
/// and each `*.wit` of each directory of `deps/`.
async fn wit_files(directory: &Descriptor) -> Result<Files, Error> {
    let mut files = Files::new();
    let is_wit = |name: &str, kind: &DescriptorType| {
        matches!(kind, DescriptorType::RegularFile) && name.ends_with(".wit")
    };
    for (name, kind) in entries(directory).await? {
        if is_wit(&name, &kind) {
            let bytes = read(directory, &name).await?;
            files.insert(name.clone(), text(bytes, || name.clone())?);
        }
    }
    let Some(deps) = open(directory, DEPS).await? else {
        return Ok(files);
    };
    for (name, kind) in entries(&deps).await? {
        let path = format!("{DEPS}/{name}");
        if is_wit(&name, &kind) {
            let bytes = read(&deps, &name).await?;
            files.insert(path.clone(), text(bytes, || path)?);
        } else if matches!(kind, DescriptorType::Directory) {
            let package = open(&deps, &name)
                .await?
                .ok_or_else(|| Error::Missing(path.clone()))?;
            for (file, kind) in entries(&package).await? {
                if is_wit(&file, &kind) {
                    let path = format!("{path}/{file}");
                    let bytes = read(&package, &file).await?;
                    files.insert(path.clone(), text(bytes, || path)?);
                }
            }
        }
    }
    Ok(files)
}

/// Copies the closure of each of `derivations` not yet published to the host's cache, then
/// publishes each on `locket:derivation@1` where its path holds no event.
async fn build(derivations: Vec<Derivation>) -> Result<(), Error> {
    let cache: Cache = setting(PORT)?;
    let topic = Topic::<Derivation>::open().await?;
    let mut unpublished = Vec::new();
    for derivation in derivations {
        let cas = topic.cas(&derivation.path).await?;
        if cas.current().is_none() {
            unpublished.push((derivation, cas));
        }
    }
    if unpublished.is_empty() {
        return Ok(());
    }
    let paths = unpublished.iter().map(|(derivation, _)| &derivation.path);
    proc::output(proc::nix(cache.publish(paths))).await?;
    for (derivation, cas) in unpublished {
        // A swap that fails finds the path published since it was read.
        let _published = topic.swap(cas, &derivation).await?;
    }
    Ok(())
}

impl TryFrom<wit::Derivation> for Derivation {
    type Error = locket::schema::Error;

    fn try_from(derivation: wit::Derivation) -> locket::schema::Result<Derivation> {
        Ok(Derivation {
            path: derivation.path.parse()?,
            platform: derivation.platform.into(),
        })
    }
}

impl From<Derivation> for wit::Derivation {
    fn from(derivation: Derivation) -> wit::Derivation {
        wit::Derivation {
            path: derivation.path.0,
            platform: derivation.platform.into(),
        }
    }
}

impl From<wit::Platform> for Platform {
    fn from(platform: wit::Platform) -> Platform {
        match platform {
            wit::Platform::Aarch64Linux => Platform::Aarch64Linux,
            wit::Platform::X8664Linux => Platform::X86_64Linux,
            wit::Platform::Aarch64Darwin => Platform::Aarch64Darwin,
        }
    }
}

impl From<Platform> for wit::Platform {
    fn from(platform: Platform) -> wit::Platform {
        match platform {
            Platform::Aarch64Linux => wit::Platform::Aarch64Linux,
            Platform::X86_64Linux => wit::Platform::X8664Linux,
            Platform::Aarch64Darwin => wit::Platform::Aarch64Darwin,
        }
    }
}

impl From<Kind> for wit::Kind {
    fn from(kind: Kind) -> wit::Kind {
        match kind {
            Kind::A => wit::Kind::A,
            Kind::Aaaa => wit::Kind::Aaaa,
            Kind::Caa => wit::Kind::Caa,
            Kind::Cname => wit::Kind::Cname,
            Kind::Mx => wit::Kind::Mx,
            Kind::Ns => wit::Kind::Ns,
            Kind::Srv => wit::Kind::Srv,
            Kind::Tlsa => wit::Kind::Tlsa,
            Kind::Txt => wit::Kind::Txt,
        }
    }
}

impl From<Record> for wit::Record {
    fn from(record: Record) -> wit::Record {
        wit::Record {
            name: record.name,
            kind: record.kind.into(),
            value: record.value,
        }
    }
}

impl From<Secret> for wit::Secret {
    fn from(secret: Secret) -> wit::Secret {
        wit::Secret {
            name: secret.name.to_string(),
            user: secret.user.map(|user| user.to_string()),
            file: secret.file.to_string(),
        }
    }
}

impl From<Note> for wit::Note {
    fn from(note: Note) -> wit::Note {
        match note {
            Note::Unsealed { host, user, secret } => wit::Note::Unsealed(wit::Unsealed {
                host: host.into(),
                user: user.to_string(),
                secret: secret.to_string(),
            }),
            Note::Unread(file) => wit::Note::Unread(file.to_string()),
        }
    }
}

impl From<Bucket> for wit::Bucket {
    fn from(bucket: Bucket) -> wit::Bucket {
        wit::Bucket {
            name: bucket.name,
            settings: bucket.settings.into_iter().collect(),
        }
    }
}

impl From<Ports> for wit::Ports {
    fn from(ports: Ports) -> wit::Ports {
        wit::Ports {
            tcp: ports.tcp,
            udp: ports.udp,
        }
    }
}

impl From<Requirements> for wit::Requirements {
    fn from(requirements: Requirements) -> wit::Requirements {
        let buckets = requirements.buckets.into_iter();
        wit::Requirements {
            names: requirements.names,
            records: requirements
                .records
                .into_iter()
                .map(wit::Record::from)
                .collect(),
            buckets: buckets
                .map(|(provider, buckets)| {
                    (
                        provider,
                        buckets.into_iter().map(wit::Bucket::from).collect(),
                    )
                })
                .collect(),
            ports: requirements.ports.into(),
            secrets: requirements
                .secrets
                .into_iter()
                .map(wit::Secret::from)
                .collect(),
        }
    }
}

impl From<Host> for wit::Host {
    fn from(host: Host) -> wit::Host {
        wit::Host {
            system: host.system.into(),
            requirements: host.requirements.into(),
        }
    }
}

impl From<World> for wit::World {
    fn from(world: World) -> wit::World {
        wit::World {
            imports: world.imports,
            exports: world.exports,
        }
    }
}

impl From<Component> for wit::Component {
    fn from(component: Component) -> wit::Component {
        wit::Component {
            derivation: component.derivation.map(wit::Derivation::from),
            world: component.world.into(),
            requirements: component.requirements,
        }
    }
}

impl From<Evaluated> for wit::Evaluated {
    fn from(evaluated: Evaluated) -> wit::Evaluated {
        wit::Evaluated {
            hosts: evaluated
                .hosts
                .into_iter()
                .map(|(name, host)| (name.into(), host.into()))
                .collect(),
            components: evaluated
                .components
                .into_iter()
                .map(|(name, component)| (name.into(), component.into()))
                .collect(),
            notes: evaluated.notes.into_iter().map(wit::Note::from).collect(),
        }
    }
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Deploy`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Deploy;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:deploy-component/deploy",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:keyvalue/store@0.1.0": ::locket::keyvalue::store,
            "locket:keyvalue/atomics@0.1.0": ::locket::keyvalue::atomics,
            "locket:proc/proc@1.0.0": ::locket::proc::proc,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Deploy with_types_in self);
}
