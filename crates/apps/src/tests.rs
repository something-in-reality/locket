//! The request deadline, short here: a component that loops forever and a log that never answers
//! each end their request with 504, and the host goes on serving.

#[path = "../tests/support/mod.rs"]
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use identity::{Name, SecretKey};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode};
use log::{Log, Offset, Record};
use object::Closure;
use protocol::{App, Declaration, Newest, Roles, Topology};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::Apps;

/// The deadline the tests bound each request by.
const DEADLINE: Duration = Duration::from_secs(2);

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Serves `spin` and `topics` as host `server`, whose log is an endpoint that never answers, and
/// returns the listener's address.
async fn serve(directory: &std::path::Path) -> std::net::SocketAddr {
    let key = SecretKey::from_bytes(&[1; 32]);
    let id = key.public().to_string().parse().expect("a host id");
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("a loopback address")
        .address_lookup(MemoryLookup::new())
        .bind()
        .await
        .expect("an endpoint");
    let silent = SecretKey::from_bytes(&[9; 32]).public();
    let log = Log::new(endpoint.clone(), silent);

    let app = App {
        hosts: BTreeSet::from([name("server")]),
        domain: None,
    };
    let roles = Roles {
        log: name("server"),
        provisioner: None,
        object: BTreeSet::new(),
        builder: Vec::new(),
    };
    let topology = Topology::new(
        BTreeMap::from([(name("server"), id)]),
        roles,
        BTreeMap::from([(name("spin"), app.clone()), (name("topics"), app)]),
        BTreeSet::new(),
    )
    .expect("a topology");
    let mut declarations = Newest::default();
    declarations.extend([Record {
        offset: Offset::default(),
        time: "2026-11-18T00:00:00Z".parse().expect("a time"),
        author: silent,
        payload: Declaration {
            source: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-source"
                .parse()
                .expect("a store path"),
            closure: Closure::from(iroh_blobs::Hash::from_bytes([0x0e; 32])),
            belmont: String::from("github:012-dev/belmont/0123abc").into(),
            topology,
        },
    }]);
    let (_sender, declarations) = watch::channel(declarations);

    for app in ["spin", "topics"] {
        std::fs::copy(
            support::components().join(format!("{app}.wasm")),
            directory.join(format!("{app}.wasm")),
        )
        .expect("a component");
    }
    let apps =
        Apps::with_deadline(directory, log, endpoint, declarations, DEADLINE).expect("the apps");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(apps.serve(listener));
    address
}

// A component that loops forever is interrupted at its deadline and answered 504, and the next
// request, to another app, is served.
#[tokio::test(flavor = "multi_thread")]
async fn looping_component_is_stopped_at_its_deadline() {
    let directory = tempfile::tempdir().expect("a directory");
    let address = serve(directory.path()).await;
    let start = Instant::now();
    let (status, body) = support::get(address, "spin.localhost", "/").await;
    let elapsed = start.elapsed();
    assert_eq!(
        (status, body.as_str()),
        (
            504,
            "app `spin` passed its deadline of 2s waiting on the component\n"
        )
    );
    assert!(
        elapsed >= DEADLINE && elapsed < DEADLINE * 2,
        "answered after {elapsed:?}"
    );
    let (status, time) = support::get(address, "topics.localhost", "/time").await;
    assert_eq!(
        (status, time.as_str()),
        (200, "SystemTime { tv_sec: 0, tv_nsec: 0 }\n")
    );
}

// A component reading a log that never answers is answered 504 at its deadline, naming the log.
#[tokio::test(flavor = "multi_thread")]
async fn log_that_never_answers_is_a_gateway_timeout() {
    let directory = tempfile::tempdir().expect("a directory");
    let address = serve(directory.path()).await;
    for path in ["/read/app/topics/notes", "/append/app/topics/notes"] {
        let start = Instant::now();
        let (status, body) = support::get(address, "topics.localhost", path).await;
        let elapsed = start.elapsed();
        assert_eq!(
            (status, body.as_str()),
            (
                504,
                "app `topics` passed its deadline of 2s waiting on the log\n"
            ),
            "{path}"
        );
        assert!(
            elapsed >= DEADLINE && elapsed < DEADLINE * 2,
            "{path} answered after {elapsed:?}"
        );
    }
}
