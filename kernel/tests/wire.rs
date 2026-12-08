//! Two kernels on iroh endpoints on loopback: a request between them, and a component's blob
//! pulled from the store host that holds it.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use identity::{Credential, Host, Names, Root, Seed};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::RelayMode;
use kernel::wire::Iroh;
use kernel::{Directories, Kernel};
use locket::declaration::{self, Component, Declaration, Grants, Line, Platform, Signed, Source, World};
use locket::kernel::State;
use locket::{Blob, Client as _, Hash, Import, Interface, Principal, native};

/// The package of the test's native handler.
const ECHO: &str = "acme:echo@1";

/// The smallest component: the preamble of the component model's binary format, and nothing.
const EMPTY: &[u8] = b"\0asm\x0d\x00\x01\x00";

/// Returns a component of `source` on `hosts` whose world is `lines`.
fn component(source: Source, lines: Vec<Line>, hosts: &[&str]) -> Component {
    Component {
        source,
        world: World {
            lines,
            ..World::default()
        },
        hosts: hosts.iter().map(|&host| host.to_owned()).collect(),
        names: Vec::new(),
        access: Vec::new(),
        settings: BTreeMap::new(),
        grants: Grants::default(),
        memory: 1 << 26,
    }
}

/// Returns the line of `interface` of `package`.
fn line(package: &str, interface: Interface) -> Line {
    Line {
        package: package.to_owned(),
        interface,
    }
}

/// Returns a kernel of `credential` on an endpoint on loopback that `lookup` finds, its files
/// under `directory`, with the release `release`.
async fn start(
    credential: Credential<Host>,
    lookup: &MemoryLookup,
    directory: &Path,
    release: &Path,
) -> Kernel {
    let endpoint = iroh::Endpoint::builder(presets::Minimal)
        .secret_key(credential.seed().endpoint_key())
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("loopback is a bind address")
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("the endpoint binds");
    lookup.add_endpoint_info(endpoint.addr());
    let directories = Directories {
        root: directory.join("root"),
        state: directory.join("state"),
    };
    std::fs::create_dir_all(&directories.root).expect("the root is created");
    Kernel::host(credential, Iroh::new(endpoint), directories)
        .release(release)
        .start()
        .await
        .expect("the kernel starts")
}

#[tokio::test(flavor = "multi_thread")]
async fn two_kernels_exchange_a_request_and_a_blob_over_iroh() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let root = Seed::<Root>::from_hex(&"05".repeat(32)).expect("a seed");
    let name: identity::Name = "wire".parse().expect("a name");
    let credential = |host: &str| {
        let names = Names {
            locket: name.clone(),
            host: host.parse().expect("a name"),
        };
        Credential::new(&root, names, None)
    };
    let (one, two) = (credential("one"), credential("two"));

    let mut declaration = Declaration {
        locket: "wire".into(),
        serial: 1,
        hosts: BTreeMap::new(),
        components: BTreeMap::new(),
        issuer: None,
    };
    for (host, credential) in [("one", &one), ("two", &two)] {
        let host_of = declaration::Host {
            id: *credential.seed().id().as_bytes(),
            platform: Platform::X86_64Linux,
            system: None,
            machine: None,
        };
        declaration.hosts.insert(host.into(), host_of);
    }
    let native = |world: World, hosts: &[&str]| Component {
        world,
        ..component(Source::Native, Vec::new(), hosts)
    };
    let components = [
        (native::KERNEL, native(native::kernel(), &["one", "two"])),
        (native::BLOB, native(native::blob(), &["one"])),
        (
            "log",
            component(Source::Native, vec![line("locket:log@1", Interface::Handler)], &["one"]),
        ),
        (
            "echo",
            component(Source::Native, vec![line(ECHO, Interface::Handler)], &["two"]),
        ),
        (
            "caller",
            component(Source::Native, vec![line(ECHO, Interface::Client)], &["one"]),
        ),
        (
            "empty",
            component(
                Source::Blob(Blob {
                    hash: Hash::of(EMPTY),
                    size: EMPTY.len() as u64,
                    media_type: "application/wasm".into(),
                }),
                Vec::new(),
                &["two"],
            ),
        ),
    ];
    for (component_name, component) in components {
        declaration.components.insert(component_name.into(), component);
    }
    let encoded = locket::encode(&declaration);
    let signature = root.child(&name).sign(&encoded).to_bytes().to_vec();
    let signed = Signed {
        declaration: encoded,
        signature,
    };

    let release = directory.path().join("release");
    let empty = release.join("empty");
    std::fs::create_dir_all(&empty).expect("the release is created");
    std::fs::write(empty.join("component.wasm"), EMPTY).expect("the release is written");
    let none = directory.path().join("none");
    std::fs::create_dir_all(&none).expect("the empty release is created");

    let lookup = MemoryLookup::new();
    let one = start(one, &lookup, &directory.path().join("one"), &release).await;
    let two = start(two, &lookup, &directory.path().join("two"), &none).await;
    let echo = |principal: Principal, import: Import, request: Vec<u8>| async move {
        let mut response = format!("{principal} {} ", import.package).into_bytes();
        response.extend(request);
        locket::Result::Ok(response)
    };
    two.register("echo", ECHO, echo);
    one.declare(signed.clone()).expect("`one` applies the declaration");
    two.declare(signed).expect("`two` applies the declaration");

    let caller = one.native("caller");
    let response = caller
        .send_bytes(ECHO, Interface::Client, b"hi".to_vec())
        .await
        .expect("`echo` answers over the wire");
    assert_eq!(response, b"component:caller@one acme:echo@1 hi");

    let running = async {
        loop {
            if two.status().components.get("empty") == Some(&State::Running) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let pulled = tokio::time::timeout(Duration::from_secs(30), running).await;
    assert!(pulled.is_ok(), "`empty` does not run: {:?}", two.status());
}
