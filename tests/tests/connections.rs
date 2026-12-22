//! A component reaches nothing that it is not connected for: each import admits the calls whose names
//! its connection lists, and no other.

use std::assert_matches;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::Method;
use identity::{SSH_HOST, Seed};
use manifest::Locket;
use p256::ecdsa::Signature;
use p256::ecdsa::signature::Verifier as _;
use p256::pkcs8::DecodePrivateKey as _;
use schema::connection::{Connections, Names, ROOT};
use schema::declaration::Declaration;
use schema::interface::{filesystem, kernel};
use schema::kernel::{Diagnostic, State};
use schema::native::KERNEL;
use schema::test::GUEST;
use schema::{Event as _, Hostname, Name, Placement, Principal};
use serde_json::json;
use tests::guests::probe::bindings::wasi::filesystem::types::ErrorCode as FilesystemError;
use tests::guests::probe::bindings::wasi::http::types::ErrorCode as HttpError;
use tests::guests::probe::bindings::wasi::sockets::ip_name_lookup::ErrorCode as LookupError;
use tests::guests::probe::bindings::wasi::sockets::types::ErrorCode as SocketError;
use tests::guests::probe::{Bind, Connect, Directories, Fetch, ReadFile, Resolve, Token, Write};
use tests::{Sim, each_seed, hand, locket, placed, probed, probing};

/// The component that runs sshd, a program of its host.
const SHELL: Name = Name::from_static("shell");

/// The file in which `shell` writes sshd's host key, in its directory.
const HOST_KEY: &str = "ssh_host_ecdsa_key";

/// The host of GitHub's API, which the GitHub stand-in serves.
const GITHUB: &str = "api.github.com";

/// The host of Cloudflare's API, which the Cloudflare stand-in serves.
const CLOUDFLARE: &str = "api.cloudflare.com";

/// The audience of a token a test requests.
const AUDIENCE: &str = "https://sts.example.org";

/// The hostname of the relay a locket configures to issue its tokens.
const RELAY: Hostname = Hostname::from_static("relay.example.org");

/// Starts the canonical locket with the app `probe` on `guest`, with `connect` as the lines of its
/// `[connect]` table.
async fn started(connect: &str) -> (Sim, Placement) {
    probed(locket(), GUEST, &probing(connect)).await
}

/// Returns the connections of `component` in `declaration`.
fn connections<'a>(declaration: &'a mut Declaration, component: &Name) -> &'a mut Connections {
    let component = declaration.components.get_mut(component);
    let component = component.expect("the component is declared");
    &mut component.instance.connections
}

/// Returns the probe's `write` of `written` as the file `path`.
fn write(path: &str) -> Write {
    Write {
        path: path.to_owned(),
        contents: b"written".to_vec(),
    }
}

#[test]
fn a_filesystem_import_sees_only_the_components_own_directory() {
    each_seed(async || {
        let (sim, probe) = started("\"filesystem/preopens\" = [\"/state\"]").await;
        let operator = sim.operator();
        let given = operator.call(&probe, Directories).await;
        assert_eq!(given, Ok(vec!["/state".to_owned()]));
        assert_eq!(
            operator.call(&probe, write("/state/file")).await,
            Ok(Ok(()))
        );
        let escaped = operator.call(&probe, write("/state/../etc/file")).await;
        assert_eq!(escaped, Ok(Err(FilesystemError::NotPermitted)));
        let written = BTreeMap::from([(PathBuf::from("file"), b"written".to_vec())]);
        let guest = sim.host(&GUEST);
        assert_eq!(guest.state(probe.component.as_str()), written);
        assert_eq!(guest.state("etc"), BTreeMap::new());
    });
}

#[test]
fn an_app_connected_for_the_hosts_files_reads_any_path() {
    each_seed(async || {
        let (sim, probe) = started("").await;
        let guest = sim.host(&GUEST);
        let etc = guest.directories().root.join("etc");
        std::fs::create_dir_all(&etc).expect("the host's directory is created");
        std::fs::write(etc.join("hostname"), "guest").expect("the host's file is written");
        let component = &probe.component;
        hand(&sim, &GUEST, |declaration| {
            let root = Names::only(ROOT).expect("a name");
            let connections = connections(declaration, component);
            let connected = std::mem::take(connections);
            *connections = connected.with(filesystem::PREOPENS, KERNEL, [root]);
        })
        .await;
        let operator = sim.operator();
        let root = async || {
            let given = operator.call(&probe, Directories).await.ok()?;
            (given == ["/"]).then_some(())
        };
        sim.until(root).await;
        let read = ReadFile {
            path: "/etc/hostname".to_owned(),
        };
        assert_eq!(operator.call(&probe, read).await, Ok(Ok(b"guest".to_vec())));
    });
}

#[test]
fn a_component_not_connected_for_a_program_does_not_run_it() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let shell = placed(SHELL.as_str(), GUEST);
        hand(&sim, &GUEST, |declaration| {
            let programs = connections(declaration, &SHELL);
            programs.0.remove(&kernel::PROGRAMS);
        })
        .await;
        sim.state(&shell, |state| matches!(state, State::Replacing(Some(_))))
            .await;
        let refused = format!(
            "permission denied to component:shell@guest: `{}` is not connected to `kernel`",
            kernel::PROGRAMS
        );
        let diagnostics = sim.records(&Diagnostic::TOPIC).await.into_iter();
        let mut lines = diagnostics.filter_map(|record| {
            let line: Diagnostic = schema::decode(&record.value?).ok()?;
            (line.component == SHELL).then_some(line.line)
        });
        assert!(lines.any(|line| line.contains(&refused)));
    });
}

/// The `[connect]` line that connects the probe for GitHub's API.
fn github() -> String {
    format!("\"http/client\" = [\"{GITHUB}\"]")
}

#[test]
fn an_http_request_reaches_only_the_hosts_it_is_connected_for() {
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

/// Returns the address that each request the simulation's kernels sent to `host` went to.
fn sent_to(sim: &Sim, host: &str) -> Vec<SocketAddr> {
    let sent = sim.dns().sent.clone().into_iter();
    sent.filter(|(to, _)| to == host)
        .map(|(_, address)| address)
        .collect()
}

#[test]
fn an_http_request_reaches_no_local_address_its_name_resolves_to() {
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
fn an_http_request_reaches_its_authority_over_https_alone() {
    each_seed(async || {
        let (sim, probe) = started(&github()).await;
        let started = sim.github().requests.clone();
        let operator = sim.operator();
        for url in [
            format!("http://{GITHUB}/orgs/example"),
            format!("https://{GITHUB}:8443/orgs/example"),
        ] {
            let refused = operator.call(&probe, Fetch { url }).await;
            assert_eq!(refused, Ok(Err(HttpError::HttpRequestDenied)));
        }
        assert_eq!(sent_to(&sim, GITHUB), Vec::new());
        assert_eq!(sim.github().requests, started);
    });
}

#[test]
fn an_http_connection_for_a_local_address_reaches_nothing() {
    each_seed(async || {
        let (sim, probe) = started("\"http/client\" = [\"127.0.0.1:8443\"]").await;
        let fetch = Fetch {
            url: "https://127.0.0.1:8443/".to_owned(),
        };
        let refused = sim.operator().call(&probe, fetch).await;
        assert_eq!(refused, Ok(Err(HttpError::DestinationIpProhibited)));
        assert_eq!(sent_to(&sim, "127.0.0.1"), Vec::new());
    });
}

#[test]
fn a_component_not_connected_for_the_network_opens_no_socket() {
    each_seed(async || {
        let (sim, probe) = started("").await;
        let operator = sim.operator();
        let resolve = Resolve {
            name: GITHUB.to_owned(),
        };
        let resolved = operator.call(&probe, resolve).await;
        assert_eq!(resolved, Ok(Err(LookupError::PermanentResolverFailure)));
        let connect = Connect {
            address: SocketAddr::new(tests::SERVICES, 443).to_string(),
        };
        let connected = operator.call(&probe, connect).await;
        assert_eq!(connected, Ok(Err(SocketError::AccessDenied)));
        let bind = Bind {
            address: "127.0.0.1:8080".to_owned(),
        };
        assert_eq!(
            operator.call(&probe, bind).await,
            Ok(Err(SocketError::AccessDenied))
        );
    });
}

#[test]
fn a_token_carries_the_callers_principal_for_each_audience_it_is_connected_for() {
    each_seed(async || {
        let relayed = Locket {
            relay: Some(RELAY),
            ..locket()
        };
        let audiences = "\"key/token\" = [\"https://sts.example.org\", \"https://other.*\"]";
        let (sim, probe) = probed(relayed, GUEST, &probing(audiences)).await;
        let operator = sim.operator();
        let key = seed(&sim, &probe).p256_key();
        let guest = sim.host(&GUEST);
        let subject = Principal::Component(probe.clone()).to_string();
        for audience in [AUDIENCE, "https://other.example.org"] {
            let token = Token {
                audience: audience.to_owned(),
            };
            let before = guest.now().as_secs();
            let issued = operator.call(&probe, token).await.expect("a token");
            let after = guest.now().as_secs();
            let parts: Vec<&str> = issued.split('.').collect();
            let [header, claims, signature] = parts[..] else {
                panic!("`{issued}` is not a JWS of three parts");
            };
            let decoded = |part: &str| -> serde_json::Value {
                let bytes = URL_SAFE_NO_PAD.decode(part).expect("base64url");
                serde_json::from_slice(&bytes).expect("JSON")
            };
            let (header, claims) = ((decoded(header), header), (decoded(claims), claims));
            assert_eq!(
                (&header.0["alg"], &header.0["typ"]),
                (&json!("ES256"), &json!("JWT"))
            );
            let named = [&claims.0["iss"], &claims.0["sub"], &claims.0["aud"]];
            let expected = [
                json!(format!("https://{RELAY}")),
                json!(subject),
                json!(audience),
            ];
            assert_eq!(named, expected.each_ref());
            let at = claims.0["iat"].as_u64().expect("the time it was issued");
            assert!((before..=after).contains(&at), "issued at {at}");
            assert_eq!(claims.0["exp"].as_u64(), Some(at + 60 * 60));
            let signature = URL_SAFE_NO_PAD.decode(signature).expect("base64url");
            let signature = Signature::from_slice(&signature).expect("an ES256 signature");
            let signed = format!("{}.{}", header.1, claims.1);
            let verified = key.verifying_key().verify(signed.as_bytes(), &signature);
            verified.expect("the key derived for the caller signs its token");
        }
        let token = Token {
            audience: "https://third.example.org".to_owned(),
        };
        let refused = operator.call(&probe, token).await;
        let named = "is not connected to `kernel` for `https://third.example.org`";
        assert_matches!(refused, Err(schema::Error::Reject(refused)) if refused.contains(named));
    });
}

#[test]
fn a_locket_that_states_no_relay_issues_no_token() {
    each_seed(async || {
        let (sim, probe) = started("\"key/token\" = [\"*\"]").await;
        let token = Token {
            audience: AUDIENCE.to_owned(),
        };
        let refused = sim.operator().call(&probe, token).await;
        let unissued = |refused: &str| !refused.contains("permission denied");
        assert_matches!(refused, Err(schema::Error::Reject(refused)) if unissued(&refused));
    });
}

/// Returns the seed of `placement` in the canonical locket, derived from `sim`'s root: the
/// component's child of its site's.
fn seed(sim: &Sim, placement: &Placement) -> Seed<identity::Component> {
    let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
    locket
        .child(placement.site.name())
        .component(&placement.component)
}

#[test]
fn the_shells_host_key_is_the_one_the_client_expects() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let shell = placed(SHELL.as_str(), GUEST);
        let guest = sim.host(&GUEST);
        let written = sim
            .until(async || guest.state(SHELL.as_str()).remove(Path::new(HOST_KEY)))
            .await;
        let written = String::from_utf8(written).expect("PEM");
        let written = p256::SecretKey::from_pkcs8_pem(&written).expect("a P-256 key");
        let derived = seed(&sim, &shell).named_p256_key(SSH_HOST);
        assert_eq!(written.to_bytes(), derived.to_bytes());
    });
}
