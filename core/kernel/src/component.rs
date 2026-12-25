//! What a host's system has of each component: `/etc/locket/components/<name>.json`, which nix writes, and the
//! package that it names.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use schema::database::Hash;
use schema::declaration::World;
use schema::nix::StorePath;
use schema::{Interface, Name, setting};
use serde::{Deserialize, Serialize};
use wasmtime::component::InstancePre;

use crate::instance::because;
use crate::state::{self, Network, State};
use crate::{Error, engine};

/// The directory of the files, below a host's root.
pub const DIRECTORY: &str = "etc/locket/components";

/// The name of a component's file in its package.
pub const WASM: &str = "component.wasm";

/// A component as the system of its host has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// The directory of its `component.wasm`.
    pub package: PathBuf,
    /// The most memory of an instance, in bytes.
    pub memory: u64,
    /// Its environment.
    pub settings: BTreeMap<String, String>,
    /// All that it may call, and what it answers.
    pub world: World,
}

/// A component's file, which its path in the store tells from every other version of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Installed {
    pub(crate) version: StorePath,
    pub(crate) component: Component,
}

/// Every component of a system.
pub(crate) type Components = BTreeMap<Name, Installed>;

/// A component compiled and linked. It holds the compilation, which others of the same file share.
pub(crate) struct Loaded {
    pub(crate) pre: InstancePre<State>,
    pub(crate) component: Arc<wasmtime::component::Component>,
}

/// Returns the components of the system below `root`, by name. A host whose system has none has no directory of
/// them.
pub(crate) fn installed(root: &Path) -> io::Result<Components> {
    let entries = match std::fs::read_dir(root.join(DIRECTORY)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    let store = root.canonicalize()?;
    let entries = entries.map(|entry| {
        let path = entry?.path();
        let read = read(&store, &path);
        read.map_err(|error| io::Error::new(error.kind(), format!("`{}`: {error}", path.display())))
    });
    entries.collect()
}

fn read(root: &Path, path: &Path) -> io::Result<(Name, Installed)> {
    let name = path.file_stem().and_then(|name| name.to_str());
    let name = name.unwrap_or_default().parse::<Name>();
    let file = path.canonicalize()?;
    let version = file.strip_prefix(root).unwrap_or(&file).to_str();
    let version = format!("/{}", version.unwrap_or_default().trim_start_matches('/'));
    let installed = Installed {
        version: version.parse::<StorePath>().map_err(io::Error::other)?,
        component: serde_json::from_slice(&std::fs::read(&file)?)?,
    };
    Ok((name.map_err(io::Error::other)?, installed))
}

impl Component {
    /// Checks that the component loads: that it imports nothing which its world does not, exports all that its world
    /// does, and has no setting that the kernel gives it.
    pub async fn check(&self) -> Result<(), Error> {
        if let Some(given) = self.settings.keys().find(|it| setting::is_kernels(it)) {
            let why = format!("the kernel gives each component its setting `{given}`");
            return Err(Error::Component(why));
        }
        engine::create().map_err(Error::Engine)?;
        let loaded = self.load(None, Path::new("/")).await;
        let ty = loaded.map_err(Error::Component)?.component.component_type();
        let exports = ty.exports(engine::engine());
        let exports: Vec<Interface> = exports.filter_map(|(it, _)| it.parse().ok()).collect();
        match self
            .world
            .exports
            .iter()
            .find(|it| !exports.iter().any(|export| export.serves(it)))
        {
            Some(export) => Err(Error::Component(format!("it does not export `{export}`"))),
            None => Ok(()),
        }
    }

    /// Returns the component, whose package is below `root`, linked, or why it does not load.
    pub(crate) async fn load(
        &self,
        network: Option<&Network>,
        root: &Path,
    ) -> Result<Loaded, String> {
        let package = self.package.strip_prefix("/").unwrap_or(&self.package);
        let file = root.join(package).join(WASM);
        let wasm = crate::blocking(|| std::fs::read(&file));
        let wasm = wasm.map_err(|error| because(&format!("read `{}`", file.display()), error))?;
        let wasm = Bytes::from(wasm);
        let component = engine::compile(Hash::of(&wasm), wasm).await;
        let component = component.map_err(|error| because("compile", error))?;
        let linker = state::linker(network, &self.world, &component);
        let pre = linker.and_then(|linker| linker.instantiate_pre(&component));
        let pre = pre.map_err(|error| because("link", error))?;
        Ok(Loaded { pre, component })
    }
}

#[cfg(test)]
mod tests {
    use schema::interface::database::READ;
    use schema::interface::http::HANDLER;
    use schema::setting::HOST;

    use super::*;

    #[tokio::test]
    async fn a_component_passes_only_if_its_world_says_what_it_imports_and_exports() {
        let package = tempfile::tempdir().expect("a directory");
        let clock = r#"(component (import "wasi:clocks/monotonic-clock@0.3.2" (instance)))"#;
        let reader = |interface: &str| {
            format!(
                r#"(component (import "{interface}" (instance
                    (type $error' (variant (case "retry" string) (case "reject" string)))
                    (export "error" (type $error (eq $error')))
                    (export "next" (func async (result (result (error $error))))))))"#
            )
        };
        let (reader, before) = (reader(&READ), reader(&format!("{}-before", &*READ)));
        let reads = World {
            imports: vec![READ],
            ..World::default()
        };
        let world = |exports: &[Interface]| World {
            exports: exports.to_vec(),
            ..World::default()
        };
        let host = [(HOST.to_owned(), "laptop".to_owned())];
        for (wasm, world, settings, refused) in [
            ("(component)", world(&[]), [].into(), None),
            (clock, world(&[]), [].into(), None),
            (
                reader.as_str(),
                world(&[]),
                [].into(),
                Some("database/read"),
            ),
            (before.as_str(), reads, [].into(), None),
            (
                "(component)",
                world(&[HANDLER]),
                [].into(),
                Some("does not export"),
            ),
            (
                "(component)",
                world(&[]),
                host.into(),
                Some("setting `host`"),
            ),
        ] {
            std::fs::write(package.path().join(WASM), wasm).expect("the component is written");
            let component = Component {
                package: package.path().to_owned(),
                memory: 1 << 20,
                settings,
                world,
            };
            let checked = component.check().await.map_err(|error| error.to_string());
            let expected = match (&checked, refused) {
                (Ok(()), None) => true,
                (Err(why), Some(refused)) => why.contains(refused),
                _ => false,
            };
            assert!(expected, "{wasm}: {checked:?}");
        }
    }
}
