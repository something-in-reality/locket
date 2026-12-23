//! The kernels of the canonical locket that the unit tests start.

use std::collections::BTreeSet;
use std::path::Path;

use identity::{Credential, EndpointId, Names};
use schema::Name;
use schema::test::{LOCKET, root};

use crate::{Builder, Directories, Kernel};

/// Returns the directories of a kernel under `directory`.
fn directories(directory: &Path) -> Directories {
    Directories {
        root: directory.join("root"),
        state: directory.join("state"),
    }
}

/// Returns a builder for the kernel of `host` in the canonical locket, on `network`, which stores
/// its files under `directory`.
pub(crate) fn host(network: &net::Network, directory: &Path, host: Name) -> Builder {
    let names = Names {
        locket: LOCKET,
        host,
    };
    let credential = Credential::new(&root(0), names, None);
    let endpoint = network.endpoint(EndpointId::from(credential.seed().id()), BTreeSet::new());
    Kernel::host(credential, endpoint, directories(directory))
}
