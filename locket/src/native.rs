//! The native components: their names, their worlds, and how they send to a component by name.
//!
//! A native component is code linked into the kernel, stated in the declaration like any other
//! with [`Source::Native`](crate::declaration::Source::Native). `deploy` adds each of
//! [`components`] to the declaration it evaluates.

use std::future::Future;

use world::{Interface, Line, World};

use crate::bucket::Bucket;
use crate::declaration::Signed;
use crate::deploy::Deploy;
use crate::dns::Record;
use crate::kernel::{Declare, Diagnostic, Status};
use crate::machine::Machine;
use crate::nix::{Run, Switch};
use crate::provider::Resource;
use crate::{Event, Package, Request, Result, decode, encode, imports, ssh};

/// The kernel, on every host.
pub const KERNEL: &str = "kernel";

/// The store of blobs the log names, on the store hosts.
pub const BLOB: &str = "blob";

/// The remote shell, on every host.
pub const SSH: &str = "ssh";

/// The command's own requests, on the host it runs on.
pub const LOCKET: &str = "locket";

/// Returns each native component's name and world.
pub fn components() -> [(&'static str, World); 4] {
    [(KERNEL, kernel()), (BLOB, blob()), (SSH, ssh()), (LOCKET, locket())]
}

/// Returns the kernel's world: it reads `locket:declaration`, publishes `locket:status` and
/// `locket:diagnostic`, and handles and sends `locket:kernel`.
pub fn kernel() -> World {
    world(&[
        (Signed::TOPIC, Interface::Reader),
        (Status::TOPIC, Interface::Producer),
        (Diagnostic::TOPIC, Interface::Producer),
        (Declare::PACKAGE, Interface::Handler),
        (Declare::PACKAGE, Interface::Client),
    ])
}

/// Returns `blob`'s world: it asks `log` which blobs its events name.
pub fn blob() -> World {
    world(&[(crate::log::Named::PACKAGE, Interface::Client)])
}

/// Returns `ssh`'s world: it handles `locket:ssh`.
pub fn ssh() -> World {
    world(&[(ssh::PACKAGE, Interface::Handler)])
}

/// Returns the command's world: it sends to `deploy`, the providers, `ssh` and the kernels, and
/// reads the topics it renders.
pub fn locket() -> World {
    world(&[
        (Deploy::NAME, Interface::Client),
        (Record::PACKAGE, Interface::Client),
        (Bucket::PACKAGE, Interface::Client),
        (Machine::PACKAGE, Interface::Client),
        (ssh::PACKAGE, Interface::Client),
        (Declare::PACKAGE, Interface::Client),
        (Signed::TOPIC, Interface::Reader),
        (Run::TOPIC, Interface::Reader),
        (Switch::TOPIC, Interface::Reader),
        (Status::TOPIC, Interface::Reader),
        (Diagnostic::TOPIC, Interface::Reader),
    ])
}

/// Returns the world of `lines`.
fn world(lines: &[(&str, Interface)]) -> World {
    let lines = lines
        .iter()
        .map(|&(package, interface)| Line { package: package.into(), interface })
        .collect();
    World { lines, ..World::default() }
}

/// The imports of a native component, which also sends a package's requests to a component by
/// name: to one of several that handle the package, as the command sends to each provider.
#[allow(async_fn_in_trait, reason = "a native component's futures stay on its kernel's runtime")]
pub trait Client: crate::Client {
    /// Sends `request` on the `client` of `package` to the component `component`, on `host` or
    /// on the host [`Declaration::host`](crate::declaration::Declaration::host) chooses, and
    /// returns the response's bytes.
    fn send_bytes_to(
        &self,
        component: &str,
        host: Option<&str>,
        package: &str,
        request: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>>>;

    /// Sends `request` to the component `component` that handles its package, on `host` or on
    /// the host [`Declaration::host`](crate::declaration::Declaration::host) chooses, and returns
    /// its response.
    async fn send_to<R: Request>(
        &self,
        component: &str,
        host: Option<&str>,
        request: R,
    ) -> Result<R::Response> {
        const {
            assert!(
                imports(Self::IMPORTS, R::PACKAGE, Interface::Client),
                "the world does not import the `client` of the request's package"
            )
        };
        let request = encode(&R::Package::from(request));
        decode(&self.send_bytes_to(component, host, R::PACKAGE, request).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declaration::{Component, Declaration, Grants, Source};

    // The native components' imports are served once `log`, `deploy` and the providers are
    // stated beside them.
    #[test]
    fn native_imports_are_served() {
        let component = |source: Source, world: World| Component {
            source,
            world,
            hosts: vec!["exeter".into()],
            names: Vec::new(),
            access: Vec::new(),
            settings: Default::default(),
            grants: Grants::default(),
            memory: 1 << 20,
        };
        let handles = |packages: &[&str]| {
            world(&packages.iter().map(|&package| (package, Interface::Handler)).collect::<Vec<_>>())
        };
        let mut components: std::collections::BTreeMap<String, Component> = components()
            .into_iter()
            .map(|(name, world)| (name.into(), component(Source::Native, world)))
            .collect();
        let wasm = || {
            Source::Blob(crate::Blob {
                hash: crate::Hash([0; 32]),
                size: 0,
                media_type: "application/wasm".into(),
            })
        };
        for (name, packages) in [
            ("log", &[crate::log::Named::PACKAGE][..]),
            ("deploy", &[Deploy::NAME]),
            ("cloudflare", &[Record::PACKAGE, Bucket::PACKAGE]),
            ("google-cloud", &[Machine::PACKAGE, Bucket::PACKAGE]),
        ] {
            components.insert(name.into(), component(wasm(), handles(packages)));
        }
        let host = crate::declaration::Host {
            id: [0; 32],
            platform: crate::declaration::Platform::Aarch64Linux,
            system: None,
            machine: None,
        };
        let declaration = Declaration {
            locket: "home".into(),
            serial: 1,
            hosts: [("exeter".into(), host)].into(),
            components,
            issuer: None,
        };
        assert_eq!(declaration.problems(), Vec::<String>::new());
    }
}
