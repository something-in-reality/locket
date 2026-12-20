//! The kernels of the canonical locket that the unit tests start.

use std::collections::BTreeSet;
use std::path::Path;

use identity::{Credential, EndpointId, Names, RelayUrl};
use schema::Name;
use schema::declaration::Component;
use schema::test::{LOCKET, root};

use crate::{Builder, Directories, Kernel};

/// Returns the directories of a kernel under `directory`.
fn directories(directory: &Path) -> Directories {
    Directories {
        root: directory.join("root"),
        state: directory.join("state"),
    }
}

/// Returns a builder for the operator's kernel of the canonical locket, with `relay` and
/// `components`, on a network of its own, which stores its files under `directory`.
pub(crate) fn operator(
    directory: &Path,
    relay: Option<RelayUrl>,
    components: impl IntoIterator<Item = (Name, Component)>,
) -> Builder {
    let locket = root(0).child(&LOCKET);
    let network = net::Network::new(0);
    let endpoint = network.endpoint(EndpointId::from(locket.id()), BTreeSet::new());
    Kernel::operator(
        LOCKET,
        locket,
        relay,
        components,
        endpoint,
        directories(directory),
    )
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
