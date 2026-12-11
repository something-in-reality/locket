//! A component reaches nothing outside its world: each import the kernel serves reaches only what
//! the component's grant names.

use std::assert_matches;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::Method;
use identity::{Claims, Credential, Names, Seed};
use locket_test::guests::test::probe::probe::{
    Bind, Connect, Directories, Fetch, Key, Resolve, Run, Sign, Token, Write,
};
use locket_test::guests::wasi::filesystem::types::ErrorCode as FilesystemError;
use locket_test::guests::wasi::http::types::ErrorCode as HttpError;
use locket_test::guests::wasi::sockets::ip_name_lookup::ErrorCode as LookupError;
use locket_test::guests::wasi::sockets::types::ErrorCode as SocketError;
use locket_test::{LOCKET, Sim};
use schema::declaration::{Component, Grants, Mode, Sockets};
use schema::test::{CLOUD, GUEST};
use schema::{Name, Placement, Principal};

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

/// Starts the canonical locket, and places the guest `probe` on `guest` with `grants`.
async fn started(grants: Grants) -> (Sim, Placement) {
    placed(LOCKET, grants).await
}

/// Starts the locket `locket` states, and places the guest `probe` on `guest` with `grants`.
async fn placed(locket: &str, grants: Grants) -> (Sim, Placement) {
    let sim = Sim::builder(locket).start().await;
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
    let started = (
        sim.github().requests.clone(),
        sim.cloudflare().requests.clone(),
    );
    let fetch = |host: &str| Fetch {
        url: format!("https://{host}/orgs/example"),
    };
    assert_eq!(sim.call(&probe, fetch(GITHUB)).await, Ok(Ok(200)));
    let refused = sim.call(&probe, fetch(CLOUDFLARE)).await;
    assert_eq!(refused, Ok(Err(HttpError::HttpRequestDenied)));
    let fetched = vec![(Method::GET, "orgs/example".to_owned())];
    assert_eq!(sim.github().requests, [started.0, fetched].concat());
    assert_eq!(sim.cloudflare().requests, started.1);
}

/// Returns `text` as an address.
fn ip(text: &str) -> IpAddr {
    text.parse().expect("an address")
}

/// Returns the address each request to `host` the simulation's kernels sent was sent to.
fn sent_to(sim: &Sim, host: &str) -> Vec<SocketAddr> {
    let sent = sim.dns().sent.clone().into_iter();
    sent.filter(|(to, _)| to == host)
        .map(|(_, address)| address)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn an_http_request_reaches_no_local_address_its_granted_name_resolves_to() {
    let (sim, probe) = started(Grants {
        http: vec![GITHUB.to_owned()],
        ..Grants::default()
    })
    .await;
    let started = sim.github().requests.clone();
    let local = vec![
        ip("169.254.169.254"),
        ip("127.0.0.1"),
        ip("::ffff:10.0.0.1"),
    ];
    sim.dns().names.insert(GITHUB.to_owned(), local);
    let fetch = Fetch {
        url: format!("https://{GITHUB}/orgs/example"),
    };
    let refused = sim.call(&probe, fetch).await;
    assert_eq!(refused, Ok(Err(HttpError::DestinationIpProhibited)));
    assert_eq!(sent_to(&sim, GITHUB), Vec::new());
    assert_eq!(sim.github().requests, started);
}

#[tokio::test(start_paused = true)]
async fn an_http_request_is_sent_to_the_address_its_host_was_checked_at() {
    let (sim, probe) = started(Grants {
        http: vec![GITHUB.to_owned()],
        ..Grants::default()
    })
    .await;
    let resolved = vec![ip("10.0.0.1"), ip("192.0.2.7")];
    sim.dns().names.insert(GITHUB.to_owned(), resolved);
    let fetch = Fetch {
        url: format!("https://{GITHUB}/orgs/example"),
    };
    assert_eq!(sim.call(&probe, fetch).await, Ok(Ok(200)));
    assert_eq!(
        sent_to(&sim, GITHUB),
        [SocketAddr::new(ip("192.0.2.7"), 443)]
    );
}

#[tokio::test(start_paused = true)]
async fn an_http_grant_of_a_local_address_reaches_that_address() {
    let (sim, probe) = started(Grants {
        http: vec!["127.0.0.1".to_owned()],
        ..Grants::default()
    })
    .await;
    let fetch = Fetch {
        url: format!("http://127.0.0.1:{OTHER}/"),
    };
    let answered = sim.call(&probe, fetch).await;
    assert_eq!(answered, Ok(Err(HttpError::DestinationNotFound)));
    let sent = SocketAddr::new(ip("127.0.0.1"), OTHER);
    assert_eq!(sent_to(&sim, "127.0.0.1"), [sent]);
}

#[tokio::test(start_paused = true)]
async fn a_socket_resolves_only_the_names_its_connect_grant_states() {
    let sockets = Sockets {
        connect: vec![format!("db.example.org:{CONNECT}")],
        ..Sockets::default()
    };
    let (sim, probe) = started(Grants {
        sockets,
        ..Grants::default()
    })
    .await;
    let names = [
        ("db.example.org", "192.0.2.7"),
        ("other.example.org", "192.0.2.8"),
    ];
    for (name, address) in names {
        sim.dns().names.insert(name.to_owned(), vec![ip(address)]);
    }
    let resolve = |name: &str| Resolve {
        name: name.to_owned(),
    };
    let granted = sim.call(&probe, resolve("db.example.org")).await;
    assert_eq!(granted, Ok(Ok(vec!["192.0.2.7".to_owned()])));
    let refused = sim.call(&probe, resolve("other.example.org")).await;
    assert_eq!(refused, Ok(Err(LookupError::AccessDenied)));
}

#[tokio::test(start_paused = true)]
async fn a_connect_grant_reaches_no_local_address_its_name_resolves_to() {
    let sockets = Sockets {
        connect: vec![format!("backend.example.org:{CONNECT}")],
        ..Sockets::default()
    };
    let (sim, probe) = started(Grants {
        sockets,
        ..Grants::default()
    })
    .await;
    let name = "backend.example.org".to_owned();
    sim.dns().names.insert(name.clone(), vec![ip("127.0.0.1")]);
    let resolved = sim.call(&probe, Resolve { name }).await;
    assert_eq!(resolved, Ok(Err(LookupError::AccessDenied)));
    let connect = Connect {
        address: format!("127.0.0.1:{CONNECT}"),
    };
    let refused = sim.call(&probe, connect).await;
    assert_eq!(refused, Ok(Err(SocketError::AccessDenied)));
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

/// Returns the probe's seed on `host` of the canonical locket under `sim`'s root.
fn probes_seed(sim: &Sim, probe: &Placement, host: Name) -> Seed<identity::Component> {
    let names = Names {
        locket: schema::test::LOCKET,
        host,
    };
    let root = schema::test::root(sim.seed());
    Credential::new(&root, names, None)
        .seed()
        .component(&probe.component)
}

/// Returns whether the JWK `key` verifies `signature`, ES256's `r` and `s`, of `data`.
fn verifies(key: &str, data: &[u8], signature: &[u8]) -> bool {
    let jwk: serde_json::Value = serde_json::from_str(key).expect("a JWK");
    let coordinate = |name: &str| {
        let text = jwk[name].as_str().expect("a coordinate");
        URL_SAFE_NO_PAD.decode(text).expect("base64url")
    };
    let point = [vec![4], coordinate("x"), coordinate("y")].concat();
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
        .verify(data, signature)
        .is_ok()
}

/// Returns the probe's `sign` of `data` by the key named `name`.
fn sign(name: &str, data: &[u8]) -> Sign {
    Sign {
        name: name.to_owned(),
        data: data.to_vec(),
    }
}

/// Returns the probe's `key` named `name`.
fn key(name: &str) -> Key {
    Key {
        name: name.to_owned(),
    }
}

#[tokio::test(start_paused = true)]
async fn the_kernel_signs_by_name_with_the_callers_derived_key() {
    let (sim, probe) = started(Grants::default()).await;
    let named = probes_seed(&sim, &probe, GUEST).named_p256_key("example.org");
    let held = sim.call(&probe, key("example.org")).await;
    assert_eq!(held, Ok(identity::jwk(&named)));
    let signed = sim.call(&probe, sign("example.org", b"signed")).await;
    assert_eq!(signed, Ok(identity::sign(&named, b"signed").to_vec()));
}

#[tokio::test(start_paused = true)]
async fn a_key_is_the_public_half_of_what_sign_signs_with_by_its_name() {
    let (sim, probe) = started(Grants::default()).await;
    let public = sim.call(&probe, key("account")).await.expect("a key");
    let signed = sim.call(&probe, sign("account", b"signed")).await;
    assert!(verifies(&public, b"signed", &signed.expect("a signature")));
}

#[tokio::test(start_paused = true)]
async fn two_names_give_two_keys() {
    let (sim, probe) = started(Grants::default()).await;
    let one = sim.call(&probe, key("example.org")).await.expect("a key");
    let other = sim
        .call(&probe, key("mail.example.org"))
        .await
        .expect("a key");
    assert_ne!(one, other);
}

#[tokio::test(start_paused = true)]
async fn one_name_on_two_hosts_gives_two_keys() {
    let sim = Sim::builder(LOCKET).start().await;
    let probe = sim
        .place("probe", sim.guest("probe", &[GUEST, CLOUD]))
        .await;
    let on_cloud = Placement {
        host: CLOUD,
        ..probe.clone()
    };
    let guests = sim.call(&probe, key("example.org")).await.expect("a key");
    let clouds = sim
        .call(&on_cloud, key("example.org"))
        .await
        .expect("a key");
    assert_ne!(guests, clouds);
}

#[tokio::test(start_paused = true)]
async fn a_signature_under_any_name_is_not_a_token_the_issuers_key_set_verifies() {
    let (sim, probe) = started(Grants::default()).await;
    let tokens = identity::jwk(&probes_seed(&sim, &probe, GUEST).p256_key());
    let claims = Claims::new(
        format!("https://{RELAY}"),
        Principal::Component(probe.clone()).to_string(),
        AUDIENCE.to_owned(),
        0,
    );
    let signed = identity::token(&probes_seed(&sim, &probe, GUEST).p256_key(), &claims);
    let (input, _) = signed.rsplit_once('.').expect("a signed token");
    let subject = Principal::Component(probe.clone()).to_string();
    for name in ["", "token", AUDIENCE, subject.as_str()] {
        let forged = sim.call(&probe, sign(name, input.as_bytes())).await;
        let forged = forged.expect("a signature");
        assert!(!verifies(&tokens, input.as_bytes(), &forged), "{name:?}");
    }
}
