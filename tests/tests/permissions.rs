//! A component calls what its world imports, and reaches nothing else: the one component that
//! exports an interface answers it, and what the kernel answers is the component's own.

use std::assert_matches;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use identity::Seed;
use manifest::Locket;
use p256::ecdsa::Signature;
use p256::ecdsa::signature::Verifier as _;
use schema::database::{Database as _, Start};
use schema::declaration::Source;
use schema::interface::database::READ;
use schema::interface::programs;
use schema::kernel::{State, Status};
use schema::test::{CLOUD, GUEST};
use schema::{Caller, Error, Event as _, Hostname, Interface, Placement, Request as _};
use serde_json::json;
use tests::guests::probe::bindings::wasi::filesystem::types::ErrorCode as FilesystemError;
use tests::guests::probe::bindings::wasi::http::types::ErrorCode as HttpError;
use tests::guests::probe::bindings::wasi::sockets::ip_name_lookup::ErrorCode as LookupError;
use tests::guests::probe::bindings::wasi::sockets::types::ErrorCode as SocketError;
use tests::guests::probe::{Bind, Connect, Directories, Fetch, ReadFile, Resolve, Token, Write};
use tests::guests::prover::Check;
use tests::guests::prover::bindings::verify::prover::prover::Proof;
use tests::{PLAIN, Sim, each_seed, hand, locket, placed, probed, with_apps};

/// The host of GitHub's API, which the GitHub stand-in serves.
const GITHUB: &str = "api.github.com";

/// The audience of a token a test requests.
const AUDIENCE: &str = "https://sts.example.org";

/// The hostname of the relay a locket configures to issue its tokens.
const RELAY: Hostname = Hostname::from_static("relay.example.org");

/// Starts the canonical locket with the app `probe` on `guest`.
async fn started() -> (Sim, Placement) {
    probed(locket(), GUEST, PLAIN).await
}

#[test]
fn each_component_of_locket_links_with_its_world() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        for (name, component) in sim.declaration().components {
            let native = component.instance.source == Source::Native;
            for host in component.hosts.iter().filter(|_| !native) {
                let component = placed(name.as_str(), host.clone());
                let state = sim.state(&component, |state| *state == State::Running);
                assert_eq!(state.await, State::Running);
            }
        }
    });
}

#[test]
fn an_app_calls_what_its_world_imports_and_nothing_else() {
    each_seed(async || {
        let apps = [("prover", GUEST), ("verifier", CLOUD), ("run", CLOUD)];
        let sim = Sim::builder(with_apps(locket(), &apps))
            .app("github:test/prover", "prover", PLAIN)
            .app("github:test/verifier", "verifier", PLAIN)
            .app("github:test/run", "run", PLAIN)
            .start()
            .await;
        let check = || Check {
            proof: Proof {
                digest: b"x".to_vec(),
                took: 1,
            },
        };
        let prover = placed("prover", GUEST);
        let verifier = sim.component(&placed("verifier", CLOUD));
        assert_eq!(verifier.call(&prover, check()).await, Ok(true));
        let run = sim.component(&placed("run", CLOUD));
        let reason = |refused: &str, interface: &Interface| {
            refused.contains(&format!("its world does not import `{interface}`"))
        };
        let refused = run.call(&prover, check()).await;
        assert_matches!(refused, Err(Error::Reject(refused)) if reason(&refused, &Check::INTERFACE));
        let refused = run.database().next(&Status::TOPIC, None, Start::All).await;
        assert_matches!(refused, Err(Error::Reject(refused)) if reason(&refused, &READ));
    });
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
        let (sim, probe) = started().await;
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
fn a_component_that_is_root_has_every_file_of_its_host() {
    each_seed(async || {
        let (sim, probe) = started().await;
        let guest = sim.host(&GUEST);
        let etc = guest.directories().root.join("etc");
        std::fs::create_dir_all(&etc).expect("the host's directory is created");
        std::fs::write(etc.join("hostname"), "guest").expect("the host's file is written");
        let component = &probe.component;
        hand(&sim, &GUEST, |declaration| {
            let probe = declaration
                .components
                .get_mut(component)
                .expect("the probe");
            probe.instance.world.imports.push(programs::UNSAFE);
        })
        .await;
        let operator = sim.operator();
        let root = async || {
            let given = operator.call(&probe, Directories).await.ok()?;
            (given == ["/", "/state"]).then_some(())
        };
        sim.until(root).await;
        let read = ReadFile {
            path: "/etc/hostname".to_owned(),
        };
        assert_eq!(operator.call(&probe, read).await, Ok(Ok(b"guest".to_vec())));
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
        let (sim, probe) = started().await;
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
        let (sim, probe) = started().await;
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
fn an_http_request_goes_over_https_alone() {
    each_seed(async || {
        let (sim, probe) = started().await;
        let started = sim.github().requests.clone();
        let fetch = Fetch {
            url: format!("http://{GITHUB}/orgs/example"),
        };
        let refused = sim.operator().call(&probe, fetch).await;
        assert_eq!(refused, Ok(Err(HttpError::HttpRequestDenied)));
        assert_eq!(sent_to(&sim, GITHUB), Vec::new());
        assert_eq!(sim.github().requests, started);
    });
}

#[test]
fn an_http_request_to_a_local_address_reaches_nothing() {
    each_seed(async || {
        let (sim, probe) = started().await;
        let fetch = Fetch {
            url: "https://127.0.0.1:8443/".to_owned(),
        };
        let refused = sim.operator().call(&probe, fetch).await;
        assert_eq!(refused, Ok(Err(HttpError::DestinationIpProhibited)));
        assert_eq!(sent_to(&sim, "127.0.0.1"), Vec::new());
    });
}

#[test]
fn an_app_opens_no_socket() {
    each_seed(async || {
        let (sim, probe) = started().await;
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
fn a_token_names_its_caller_and_its_audience() {
    each_seed(async || {
        let relayed = Locket {
            relay: Some(RELAY),
            ..locket()
        };
        let (sim, probe) = probed(relayed, GUEST, PLAIN).await;
        let operator = sim.operator();
        let key = seed(&sim, &probe).p256_key();
        let guest = sim.host(&GUEST);
        let subject = Caller::Component(probe.clone()).to_string();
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
    });
}

#[test]
fn a_locket_that_states_no_relay_issues_no_token() {
    each_seed(async || {
        let (sim, probe) = started().await;
        let token = Token {
            audience: AUDIENCE.to_owned(),
        };
        let refused = sim.operator().call(&probe, token).await;
        let unissued = |refused: &str| !refused.contains("permission denied");
        assert_matches!(refused, Err(Error::Reject(refused)) if unissued(&refused));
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
