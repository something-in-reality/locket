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
use locket_test::{LOCKET, Sim, each_seed};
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

/// A program of the host the probe is granted, which the stand-in machine answers.
const PROGRAM: &str = "readlink";

/// The audience the probe is granted tokens for, as a test states it.
const AUDIENCE: &str = "https://sts.example.org";

/// The hostname of the relay a locket states to issue its tokens.
const RELAY: &str = "relay.example.org";

/// The flake of the guest `probe`.
const PROBE: &str = "github:test/probe";

/// An address of TEST-NET-1 (RFC 5737), which no host holds.
const UNHELD: &str = "192.0.2.1";

/// Returns `locket.toml` of the locket `locket` with the app `probe` on `hosts`, as TOML.
fn probing(locket: &str, hosts: &str) -> String {
    format!("{locket}\n[apps.probe]\nsource = \"{PROBE}\"\nhosts = {hosts}\nhostnames = []\n")
}

/// Returns the probe's `component.toml`, its `[grants]` table's lines `grants`.
fn granted(grants: &str) -> String {
    format!("memory = \"64 MiB\"\n\n[grants]\n{grants}\n")
}

/// Returns the probe on `host`.
fn probe(host: Name) -> Placement {
    Placement {
        component: Name::from_static("probe"),
        host,
    }
}

/// Starts the canonical locket with the app `probe` on `guest`, granted `grants`, the lines of
/// its `[grants]` table.
async fn started(grants: &str) -> (Sim, Placement) {
    placed(LOCKET, grants).await
}

/// Starts the locket `locket` states with the app `probe` on `guest`, granted `grants`, the
/// lines of its `[grants]` table.
async fn placed(locket: &str, grants: &str) -> (Sim, Placement) {
    let sim = Sim::builder(&probing(locket, r#"["guest"]"#))
        .app(PROBE, "probe", &granted(grants))
        .start()
        .await;
    (sim, probe(GUEST))
}

#[test]
fn a_filesystem_import_sees_only_granted_directories() {
    each_seed(async || {
        let grants = format!("filesystem = {{ \"{DATA}\" = \"write\", \"{CONFIG}\" = \"read\" }}");
        let sim = Sim::builder(&probing(LOCKET, r#"["guest"]"#))
            .app(PROBE, "probe", &granted(&grants))
            .undeclared()
            .start()
            .await;
        let guest = sim.host(&GUEST);
        for directory in [DATA, CONFIG] {
            let directory = guest
                .directories()
                .root
                .join(directory.trim_start_matches('/'));
            std::fs::create_dir_all(directory).expect("the host's directory is made");
        }
        sim.deploy().await;
        let (operator, probe) = (sim.operator(), probe(GUEST));
        let given = operator.call(&probe, Directories).await;
        assert_eq!(given, Ok(vec![CONFIG.to_owned(), DATA.to_owned()]));
        let write = |path: &str| Write {
            path: path.to_owned(),
            contents: b"written".to_vec(),
        };
        assert_eq!(operator.call(&probe, write("/data/file")).await, Ok(Ok(())));
        let refused = operator.call(&probe, write("/config/file")).await;
        assert_eq!(refused, Ok(Err(FilesystemError::NotPermitted)));
        let written = BTreeMap::from([(PathBuf::from("file"), b"written".to_vec())]);
        assert_eq!(guest.files(DATA), written);
        assert_eq!(guest.files(CONFIG), BTreeMap::new());
    });
}

/// The `[grants]` line of the probe granted GitHub's API.
fn github() -> String {
    format!("http = [\"{GITHUB}\"]")
}

#[test]
fn an_http_request_reaches_only_granted_hosts() {
    each_seed(async || {
        let (sim, probe) = started(&github()).await;
        let started = (
            sim.github().requests.clone(),
            sim.cloudflare().requests.clone(),
        );
        let fetch = |host: &str| Fetch {
            url: format!("https://{host}/orgs/example"),
        };
        let operator = sim.operator();
        assert_eq!(operator.call(&probe, fetch(GITHUB)).await, Ok(Ok(401)));
        let refused = operator.call(&probe, fetch(CLOUDFLARE)).await;
        assert_eq!(refused, Ok(Err(HttpError::HttpRequestDenied)));
        let fetched = vec![(Method::GET, "orgs/example".to_owned())];
        assert_eq!(sim.github().requests, [started.0, fetched].concat());
        assert_eq!(sim.cloudflare().requests, started.1);
    });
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

#[test]
fn an_http_request_reaches_no_local_address_its_granted_name_resolves_to() {
    each_seed(async || {
        let (sim, probe) = started(&github()).await;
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
        let refused = sim.operator().call(&probe, fetch).await;
        assert_eq!(refused, Ok(Err(HttpError::DestinationIpProhibited)));
        assert_eq!(sent_to(&sim, GITHUB), Vec::new());
        assert_eq!(sim.github().requests, started);
    });
}

#[test]
fn an_http_request_is_sent_to_the_address_its_host_was_checked_at() {
    each_seed(async || {
        let (sim, probe) = started(&github()).await;
        let resolved = vec![ip("10.0.0.1"), ip("192.0.2.7")];
        sim.dns().names.insert(GITHUB.to_owned(), resolved);
        let fetch = Fetch {
            url: format!("https://{GITHUB}/orgs/example"),
        };
        assert_eq!(sim.operator().call(&probe, fetch).await, Ok(Ok(401)));
        assert_eq!(
            sent_to(&sim, GITHUB),
            [SocketAddr::new(ip("192.0.2.7"), 443)]
        );
    });
}

#[test]
fn an_http_request_reaches_its_granted_authority_over_https_alone() {
    each_seed(async || {
        let [other, ..] = locket_test::ports();
        let (sim, probe) = started(&github()).await;
        let started = sim.github().requests.clone();
        let operator = sim.operator();
        for url in [
            format!("http://{GITHUB}/orgs/example"),
            format!("https://{GITHUB}:{other}/orgs/example"),
        ] {
            let refused = operator.call(&probe, Fetch { url }).await;
            assert_eq!(refused, Ok(Err(HttpError::HttpRequestDenied)));
        }
        assert_eq!(sent_to(&sim, GITHUB), Vec::new());
        assert_eq!(sim.github().requests, started);
    });
}

#[test]
fn an_http_grant_of_a_local_address_reaches_that_address() {
    each_seed(async || {
        let [other, ..] = locket_test::ports();
        let (sim, probe) = started(&format!("http = [\"127.0.0.1:{other}\"]")).await;
        let fetch = Fetch {
            url: format!("https://127.0.0.1:{other}/"),
        };
        let answered = sim.operator().call(&probe, fetch).await;
        assert_eq!(answered, Ok(Err(HttpError::DestinationNotFound)));
        let sent = SocketAddr::new(ip("127.0.0.1"), other);
        assert_eq!(sent_to(&sim, "127.0.0.1"), [sent]);
    });
}

#[test]
fn a_socket_resolves_only_the_names_its_connect_grant_states() {
    each_seed(async || {
        let [connect, ..] = locket_test::ports();
        let grants = format!("sockets = {{ connect = [\"db.example.org:{connect}\"] }}");
        let (sim, probe) = started(&grants).await;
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
        let operator = sim.operator();
        let granted = operator.call(&probe, resolve("db.example.org")).await;
        assert_eq!(granted, Ok(Ok(vec!["192.0.2.7".to_owned()])));
        let refused = operator.call(&probe, resolve("other.example.org")).await;
        assert_eq!(refused, Ok(Err(LookupError::AccessDenied)));
    });
}

#[test]
fn a_connect_grant_reaches_no_local_address_its_name_resolves_to() {
    each_seed(async || {
        let [connect, ..] = locket_test::ports();
        let grants = format!("sockets = {{ connect = [\"backend.example.org:{connect}\"] }}");
        let (sim, probe) = started(&grants).await;
        let name = "backend.example.org".to_owned();
        sim.dns().names.insert(name.clone(), vec![ip("127.0.0.1")]);
        let operator = sim.operator();
        let resolved = operator.call(&probe, Resolve { name }).await;
        assert_eq!(resolved, Ok(Err(LookupError::AccessDenied)));
        let connect = Connect {
            address: format!("127.0.0.1:{connect}"),
        };
        let refused = operator.call(&probe, connect).await;
        assert_eq!(refused, Ok(Err(SocketError::AccessDenied)));
    });
}

#[test]
fn a_socket_listens_only_on_granted_ports() {
    each_seed(async || {
        let [listen, loopback, other, _] = locket_test::ports();
        let grants = format!("sockets = {{ listen = [{listen}], loopback = [{loopback}] }}");
        let (sim, probe) = started(&grants).await;
        let operator = sim.operator();
        let mut bound = Vec::new();
        for address in [
            format!("127.0.0.1:{listen}"),
            format!("{UNHELD}:{listen}"),
            format!("127.0.0.1:{loopback}"),
            format!("{UNHELD}:{loopback}"),
            format!("127.0.0.1:{other}"),
        ] {
            bound.push(operator.call(&probe, Bind { address }).await);
        }
        let denied = Ok(Err(SocketError::AccessDenied));
        let unheld = Ok(Err(SocketError::AddressNotBindable));
        assert_eq!(
            bound,
            [Ok(Ok(())), unheld, Ok(Ok(())), denied.clone(), denied]
        );
    });
}

#[test]
fn a_socket_connects_only_to_granted_addresses() {
    each_seed(async || {
        let [connect, other, ..] = locket_test::ports();
        let grants = format!("sockets = {{ connect = [\"127.0.0.1:{connect}\"] }}");
        let (sim, probe) = started(&grants).await;
        let operator = sim.operator();
        let to = |port: u16| Connect {
            address: format!("127.0.0.1:{port}"),
        };
        let (_, connected) = tokio::join!(sim.backend(connect), operator.call(&probe, to(connect)));
        assert_eq!(connected, Ok(Ok(())));
        let refused = operator.call(&probe, to(other)).await;
        assert_eq!(refused, Ok(Err(SocketError::AccessDenied)));
    });
}

#[test]
fn a_program_runs_only_where_the_grant_names_it() {
    each_seed(async || {
        let (sim, probe) = started(&format!("proc = [\"{PROGRAM}\"]")).await;
        let run = |program: &str| Run {
            program: program.to_owned(),
            arguments: vec!["-m".to_owned(), "/run/current-system".to_owned()],
        };
        let operator = sim.operator();
        assert_eq!(operator.call(&probe, run(PROGRAM)).await, Ok(0));
        let refused = operator.call(&probe, run("systemctl")).await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
    });
}

/// The `[grants]` line of the probe granted tokens for [`AUDIENCE`].
fn audiences() -> String {
    format!("audiences = [\"{AUDIENCE}\"]")
}

#[test]
fn a_token_is_issued_by_the_lockets_relay_only_for_a_granted_audience() {
    each_seed(async || {
        let relayed = LOCKET.replacen("[locket]\n", &format!("[locket]\nrelay = \"{RELAY}\"\n"), 1);
        let (sim, probe) = placed(&relayed, &audiences()).await;
        let token = |audience: &str| Token {
            audience: audience.to_owned(),
        };
        let operator = sim.operator();
        let issued = operator
            .call(&probe, token(AUDIENCE))
            .await
            .expect("a token");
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
        let refused = operator
            .call(&probe, token("https://other.example.org"))
            .await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
    });
}

#[test]
fn a_locket_that_states_no_relay_issues_no_token() {
    each_seed(async || {
        let (sim, probe) = started(&audiences()).await;
        let token = Token {
            audience: AUDIENCE.to_owned(),
        };
        let refused = sim.operator().call(&probe, token).await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
    });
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

#[test]
fn the_kernel_signs_by_name_with_the_callers_derived_key() {
    each_seed(async || {
        let (sim, probe) = started("").await;
        let named = probes_seed(&sim, &probe, GUEST).named_p256_key("example.org");
        let operator = sim.operator();
        let held = operator.call(&probe, key("example.org")).await;
        assert_eq!(held, Ok(identity::jwk(&named)));
        let signed = operator.call(&probe, sign("example.org", b"signed")).await;
        assert_eq!(signed, Ok(identity::sign(&named, b"signed").to_vec()));
    });
}

#[test]
fn a_key_is_the_public_half_of_what_sign_signs_with_by_its_name() {
    each_seed(async || {
        let (sim, probe) = started("").await;
        let operator = sim.operator();
        let public = operator.call(&probe, key("account")).await.expect("a key");
        let signed = operator.call(&probe, sign("account", b"signed")).await;
        assert!(verifies(&public, b"signed", &signed.expect("a signature")));
    });
}

#[test]
fn two_names_give_two_keys() {
    each_seed(async || {
        let (sim, probe) = started("").await;
        let operator = sim.operator();
        let one = operator.call(&probe, key("example.org")).await;
        let other = operator.call(&probe, key("mail.example.org")).await;
        assert_ne!(one.expect("a key"), other.expect("a key"));
    });
}

#[test]
fn one_name_on_two_hosts_gives_two_keys() {
    each_seed(async || {
        let sim = Sim::builder(&probing(LOCKET, r#"["guest", "cloud"]"#))
            .app(PROBE, "probe", &granted(""))
            .start()
            .await;
        let operator = sim.operator();
        let guests = operator.call(&probe(GUEST), key("example.org")).await;
        let clouds = operator.call(&probe(CLOUD), key("example.org")).await;
        assert_ne!(guests.expect("a key"), clouds.expect("a key"));
    });
}

#[test]
fn a_signature_under_any_name_is_not_a_token_the_issuers_key_set_verifies() {
    each_seed(async || {
        let (sim, probe) = started("").await;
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
        let operator = sim.operator();
        for name in ["", "token", AUDIENCE, subject.as_str()] {
            let forged = operator.call(&probe, sign(name, input.as_bytes())).await;
            let forged = forged.expect("a signature");
            assert!(!verifies(&tokens, input.as_bytes(), &forged), "{name:?}");
        }
    });
}
