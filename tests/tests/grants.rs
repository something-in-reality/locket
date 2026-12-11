//! A component reaches nothing outside its world: each import the kernel serves reaches only what
//! the component's grant names.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::Method;
use identity::{Claims, Credential, Names};
use locket_test::guests::test::probe::probe::{
    Bind, Connect, Directories, Fetch, Key, Run, Sign, Token, Write,
};
use locket_test::guests::wasi::filesystem::types::ErrorCode as FilesystemError;
use locket_test::guests::wasi::http::types::ErrorCode as HttpError;
use locket_test::guests::wasi::sockets::types::ErrorCode as SocketError;
use locket_test::{LOCKET, Sim};
use schema::declaration::{Component, Grants, Mode, Sockets};
use schema::test::GUEST;
use schema::{Placement, Principal};

/// A directory the probe is granted to write, as a test states it.
const DATA: &str = "/data";

/// A directory the probe is granted to read, as a test states it.
const CONFIG: &str = "/config";

/// The host of GitHub's API, whose stand-in answers it.
const GITHUB: &str = "api.github.com";

/// The host of Cloudflare's API, whose stand-in answers it.
const CLOUDFLARE: &str = "api.cloudflare.com";

/// A TCP port the probe is granted to listen on for any address, as a test states it.
const LISTEN: u16 = 47391;

/// A TCP port the probe is granted to listen on for the loopback address alone.
const LOOPBACK: u16 = 47392;

/// A TCP port the probe is granted to connect to on the loopback address.
const CONNECT: u16 = 47393;

/// A TCP port no grant names.
const OTHER: u16 = 47394;

/// A program of the host the probe is granted, which the stand-in machine answers.
const PROGRAM: &str = "readlink";

/// The audience the probe is granted tokens for, as a test states it.
const AUDIENCE: &str = "https://sts.example.org";

/// The hostname of the relay a locket states to issue its tokens.
const RELAY: &str = "relay.example.org";

/// Starts the canonical locket with no component of the release, and places the guest `probe`
/// on `guest` with `grants`.
async fn started(grants: Grants) -> (Sim, Placement) {
    placed(LOCKET, grants).await
}

/// Starts the locket `locket` states with no component of the release, and places the guest
/// `probe` on `guest` with `grants`.
async fn placed(locket: &str, grants: Grants) -> (Sim, Placement) {
    let sim = Sim::builder(locket).release(&[]).start().await;
    let probe = Component {
        grants,
        ..sim.guest("probe", &[GUEST])
    };
    let probe = sim.place("probe", probe).await;
    (sim, probe)
}

#[tokio::test(start_paused = true)]
async fn a_filesystem_import_sees_only_granted_directories() {
    let filesystem = BTreeMap::from([
        (DATA.to_owned(), Mode::Write),
        (CONFIG.to_owned(), Mode::Read),
    ]);
    let (sim, probe) = started(Grants {
        filesystem,
        ..Grants::default()
    })
    .await;
    let given = sim.call(&probe, Directories).await;
    assert_eq!(given, Ok(vec![CONFIG.to_owned(), DATA.to_owned()]));
    let write = |path: &str| Write {
        path: path.to_owned(),
        contents: b"written".to_vec(),
    };
    assert_eq!(sim.call(&probe, write("/data/file")).await, Ok(Ok(())));
    let refused = sim.call(&probe, write("/config/file")).await;
    assert_eq!(refused, Ok(Err(FilesystemError::NotPermitted)));
    let written = BTreeMap::from([(PathBuf::from("file"), b"written".to_vec())]);
    assert_eq!(sim.files(&GUEST, DATA), written);
    assert_eq!(sim.files(&GUEST, CONFIG), BTreeMap::new());
}

#[tokio::test(start_paused = true)]
async fn an_http_request_reaches_only_granted_hosts() {
    let (sim, probe) = started(Grants {
        http: vec![GITHUB.to_owned()],
        ..Grants::default()
    })
    .await;
    let fetch = |host: &str| Fetch {
        url: format!("https://{host}/orgs/example"),
    };
    assert_eq!(sim.call(&probe, fetch(GITHUB)).await, Ok(Ok(200)));
    let refused = sim.call(&probe, fetch(CLOUDFLARE)).await;
    assert_eq!(refused, Ok(Err(HttpError::HttpRequestDenied)));
    assert_eq!(
        sim.github().requests,
        [(Method::GET, "orgs/example".to_owned())]
    );
    assert_eq!(sim.cloudflare().requests, []);
}

#[tokio::test(start_paused = true)]
async fn a_socket_listens_only_on_granted_ports() {
    let sockets = Sockets {
        listen: vec![LISTEN],
        loopback: vec![LOOPBACK],
        ..Sockets::default()
    };
    let (sim, probe) = started(Grants {
        sockets,
        ..Grants::default()
    })
    .await;
    let mut bound = Vec::new();
    for address in [
        format!("0.0.0.0:{LISTEN}"),
        format!("127.0.0.1:{LOOPBACK}"),
        format!("0.0.0.0:{LOOPBACK}"),
        format!("0.0.0.0:{OTHER}"),
    ] {
        bound.push(sim.call(&probe, Bind { address }).await);
    }
    let denied = Ok(Err(SocketError::AccessDenied));
    assert_eq!(bound, [Ok(Ok(())), Ok(Ok(())), denied.clone(), denied]);
}

#[tokio::test(start_paused = true)]
async fn a_socket_connects_only_to_granted_addresses() {
    let sockets = Sockets {
        connect: vec![format!("127.0.0.1:{CONNECT}")],
        ..Sockets::default()
    };
    let (sim, probe) = started(Grants {
        sockets,
        ..Grants::default()
    })
    .await;
    let connect = |port: u16| Connect {
        address: format!("127.0.0.1:{port}"),
    };
    let (_, connected) = tokio::join!(sim.backend(CONNECT), sim.call(&probe, connect(CONNECT)));
    assert_eq!(connected, Ok(Ok(())));
    let refused = sim.call(&probe, connect(OTHER)).await;
    assert_eq!(refused, Ok(Err(SocketError::AccessDenied)));
}

#[tokio::test(start_paused = true)]
async fn a_program_runs_only_where_the_grant_names_it() {
    let (sim, probe) = started(Grants {
        proc: vec![PROGRAM.to_owned()],
        ..Grants::default()
    })
    .await;
    let run = |program: &str| Run {
        program: program.to_owned(),
        arguments: vec!["-m".to_owned(), "/run/current-system".to_owned()],
    };
    assert_eq!(sim.call(&probe, run(PROGRAM)).await, Ok(0));
    let refused = sim.call(&probe, run("systemctl")).await;
    assert_matches!(refused, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn a_token_is_issued_by_the_lockets_relay_only_for_a_granted_audience() {
    let relayed = LOCKET.replacen("[locket]\n", &format!("[locket]\nrelay = \"{RELAY}\"\n"), 1);
    let grants = Grants {
        audiences: vec![AUDIENCE.to_owned()],
        ..Grants::default()
    };
    let (sim, probe) = placed(&relayed, grants).await;
    let token = |audience: &str| Token {
        audience: audience.to_owned(),
    };
    let issued = sim.call(&probe, token(AUDIENCE)).await.expect("a token");
    let claims = issued.split('.').nth(1).expect("a token's claims");
    let claims = URL_SAFE_NO_PAD.decode(claims).expect("base64url");
    let claims: serde_json::Value = serde_json::from_slice(&claims).expect("JSON");
    let root = schema::test::root(sim.seed());
    let claims = Claims::new(
        format!("https://{RELAY}"),
        Principal::Component(probe.clone()).to_string(),
        AUDIENCE.to_owned(),
        claims["iat"].as_u64().expect("the time it was issued"),
    );
    let names = Names {
        locket: schema::test::LOCKET,
        host: GUEST,
    };
    let seed = Credential::new(&root, names, None)
        .seed()
        .component(&probe.component);
    assert_eq!(issued, identity::token(&seed.p256_key(), &claims));
    let refused = sim.call(&probe, token("https://other.example.org")).await;
    assert_matches!(refused, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn a_locket_that_states_no_relay_issues_no_token() {
    let grants = Grants {
        audiences: vec![AUDIENCE.to_owned()],
        ..Grants::default()
    };
    let (sim, probe) = started(grants).await;
    let token = Token {
        audience: AUDIENCE.to_owned(),
    };
    let refused = sim.call(&probe, token).await;
    assert_matches!(refused, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn the_kernel_signs_with_the_callers_derived_key() {
    let (sim, probe) = started(Grants::default()).await;
    let names = Names {
        locket: schema::test::LOCKET,
        host: GUEST,
    };
    let root = schema::test::root(sim.seed());
    let seed = Credential::new(&root, names, None)
        .seed()
        .component(&probe.component);
    let key = seed.p256_key();
    assert_eq!(sim.call(&probe, Key).await, Ok(identity::jwk(&key)));
    let data = b"signed".to_vec();
    let signed = sim.call(&probe, Sign { data: data.clone() }).await;
    assert_eq!(signed, Ok(identity::sign(&key, &data).to_vec()));
}
