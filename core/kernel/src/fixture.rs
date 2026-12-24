//! The kernels of the canonical locket that the unit tests start, and the components of their systems.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use identity::{Credential, EndpointId, Names};
use schema::Name;
use schema::declaration::World;
use schema::nix::StorePath;
use schema::test::{LOCKET, path, root};

use crate::component::{Component, DIRECTORY, Installed, WASM};
use crate::{Builder, Directories, Kernel};

fn directories(directory: &Path) -> Directories {
    Directories {
        root: directory.join("root"),
        state: directory.join("state"),
    }
}

/// Returns the component `name` of the tests' systems, whose world is `world`.
pub(crate) fn installed(name: &Name, world: World) -> Installed {
    Installed {
        version: schema::test::version(name),
        component: Component {
            package: PathBuf::from(path(name.as_str()).as_str()),
            memory: 1 << 20,
            settings: BTreeMap::new(),
            world,
        },
    }
}

/// Puts the component `name`, whose file is `version` and whose WebAssembly is `wasm`, in the system of the host
/// whose files are in `directory`.
pub(crate) fn install(directory: &Path, name: &Name, version: &str, world: World, wasm: &str) {
    let root = directories(directory).root;
    let below = |path: &StorePath| root.join(path.as_str().trim_start_matches('/'));
    let package = below(&path(name.as_str()));
    let component = installed(name, world).component;
    let file = below(&path(version));
    let link = root.join(DIRECTORY).join(format!("{name}.json"));
    std::fs::create_dir_all(&package).expect("a directory");
    std::fs::create_dir_all(root.join(DIRECTORY)).expect("a directory");
    std::fs::write(package.join(WASM), wasm).expect("the component is written");
    let json = serde_json::to_vec(&component).expect("a component's JSON");
    std::fs::write(&file, json).expect("its file is written");
    drop(std::fs::remove_file(&link));
    std::os::unix::fs::symlink(file, link).expect("its file is linked");
}

pub(crate) fn host(network: &net::Network, directory: &Path, host: Name) -> Builder {
    let names = Names {
        locket: LOCKET,
        host,
    };
    let credential = Credential::new(&root(0), names, None);
    let endpoint = network.endpoint(EndpointId::from(credential.seed().id()), BTreeSet::new());
    Kernel::host(credential, endpoint, directories(directory))
}
