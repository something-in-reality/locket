//! A component cannot reach anything outside its world: each import the kernel serves reaches
//! only what the component's grant names.

use std::assert_matches;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::Method;
use identity::{Claims, Credential, Names, Purpose, Seed};
use manifest::Locket;
use p256::pkcs8::DecodePrivateKey as _;
use schema::declaration::Grants;
use schema::kernel::{Ended, State};
use schema::native;
use schema::test::{CLOUD, GUEST};
use schema::{Hostname, Name, Placement, Principal};
use tests::guests::probe::bindings::wasi::filesystem::types::ErrorCode as FilesystemError;
use tests::guests::probe::bindings::wasi::http::types::ErrorCode as HttpError;
use tests::guests::probe::bindings::wasi::sockets::ip_name_lookup::ErrorCode as LookupError;
use tests::guests::probe::bindings::wasi::sockets::types::ErrorCode as SocketError;
use tests::guests::probe::{
    Bind, Connect, Directories, Fetch, Key, ReadFile, Resolve, Sign, Token, Write,
};
use tests::{Sim, app, each_seed, locket};

/// The component that runs sshd, which is granted `unsafe`.
const SHELL: Name = Name::from_static("shell");

/// The file in which `shell` writes sshd's host key, in its directory.
const HOST_KEY: &str = "ssh_host_ecdsa_key";

/// The host of GitHub's API, which the GitHub stand-in serves.
const GITHUB: &str = "api.github.com";

/// The host of Cloudflare's API, which the Cloudflare stand-in serves.
const CLOUDFLARE: &str = "api.cloudflare.com";

/// The audience a test grants the probe tokens for.
const AUDIENCE: &str = "https://sts.example.org";

/// The hostname of the relay a locket configures to issue its tokens.
const RELAY: Hostname = Hostname::from_static("relay.example.org");

/// The flake of the guest `probe`.
const PROBE: &str = "github:test/probe";

/// Returns `locket` with the app `probe` on `hosts`.
fn probing(mut locket: Locket, hosts: impl IntoIterator<Item = Name>) -> Locket {
    locket
        .apps
        .insert(Name::from_static("probe"), app(hosts, []));
    locket
}

/// Returns the probe's `component.toml`, with `grants` as the lines of its `[grants]` table.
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

/// Starts the canonical locket with the app `probe` on `guest`, with `grants` as the lines of
/// its `[grants]` table.
async fn started(grants: &str) -> (Sim, Placement) {
    placed(locket(), grants).await
}

/// Starts `locket` with the app `probe` on `guest`, with `grants` as the lines of its `[grants]`
/// table.
async fn placed(locket: Locket, grants: &str) -> (Sim, Placement) {
    let sim = Sim::builder(probing(locket, [GUEST]))
        .app(PROBE, "probe", &granted(grants))
        .start()
        .await;
    (sim, probe(GUEST))
}

/// Returns the state of `placement` in its host's status once `holds` returns true for it.
async fn state(sim: &Sim, placement: &Placement, holds: impl Fn(&State) -> bool) -> State {
    sim.until(async || {
        let status = sim.status(&placement.host).await?;
        let state = status.components.get(&placement.component)?;
        holds(state).then(|| state.clone())
    })
    .await
}

/// Hands the host of `placement` the running declaration at the next serial, with the grants of
/// its component edited by `edit` into grants that the files cannot state.
async fn unstated_grants(sim: &Sim, placement: &Placement, edit: impl FnOnce(&mut Grants)) {
    let handed = sim.unstated(|declaration| {
        declaration.serial += 1;
        let component = declaration.components.get_mut(&placement.component);
        edit(&mut component.expect("the component is declared").grants);
    });
    let kernel = Placement {
        component: Name::from_static(native::KERNEL),
        host: placement.host.clone(),
    };
    let handed = sim.operator().call(&kernel, handed).await;
    assert_matches!(handed, Ok(_));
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
        let (sim, probe) = started("state = true").await;
        let operator = sim.operator();
        let given = operator.call(&probe, Directories).await;
        assert_eq!(given, Ok(vec!["/state".to_owned()]));
        assert_eq!(
            operator.call(&probe, write("/state/file")).await,
            Ok(Ok(()))
        );
        let refused = operator.call(&probe, write("/etc/file")).await;
        assert_eq!(refused, Ok(Err(FilesystemError::NoEntry)));
        let written = BTreeMap::from([(PathBuf::from("file"), b"written".to_vec())]);
        let guest = sim.host(&GUEST);
        assert_eq!(guest.state(probe.component.as_str()), written);
        assert_eq!(guest.files("etc"), BTreeMap::new());
    });
}

// An app cannot be granted `unsafe`, so the probe is granted it by a declaration of its own.
#[test]
fn a_component_with_unsafe_reads_any_host_path() {
    each_seed(async || {
        let (sim, probe) = started("").await;
        let guest = sim.host(&GUEST);
        let etc = guest.directories().root.join("etc");
        std::fs::create_dir_all(&etc).expect("the host's directory is made");
        std::fs::write(etc.join("hostname"), "guest").expect("the host's file is written");
        unstated_grants(&sim, &probe, |grants| grants.r#unsafe = true).await;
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

// The files refuse a component that imports `locket:kernel/proc` without `unsafe`, so `shell` is
// stripped of the grant by a declaration of its own.
#[test]
fn a_component_without_unsafe_cannot_link_proc() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let shell = Placement {
            component: SHELL,
            host: GUEST,
        };
        unstated_grants(&sim, &shell, |grants| grants.r#unsafe = false).await;
        let failed = state(&sim, &shell, |state| {
            matches!(state, State::Replacing(Some(_)))
        });
        let unlinked = Ended::Link("`locket:kernel/proc` requires the grant `unsafe`".to_owned());
        assert_eq!(failed.await, State::Replacing(Some(unlinked)));
    });
}

/// The `[grants]` line that grants the probe GitHub's API.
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

/// Returns the address that each request the simulation's kernels sent to `host` went to.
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
fn an_http_grant_of_a_local_address_reaches_nothing() {
    each_seed(async || {
        let (sim, probe) = started("http = [\"127.0.0.1:8443\"]").await;
        let fetch = Fetch {
            url: "https://127.0.0.1:8443/".to_owned(),
        };
        let refused = sim.operator().call(&probe, fetch).await;
        assert_eq!(refused, Ok(Err(HttpError::DestinationIpProhibited)));
        assert_eq!(sent_to(&sim, "127.0.0.1"), Vec::new());
    });
}

#[test]
fn a_component_without_the_sockets_grant_opens_no_socket() {
    each_seed(async || {
        let (sim, probe) = started("").await;
        let operator = sim.operator();
        let resolve = Resolve {
            name: GITHUB.to_owned(),
        };
        let resolved = operator.call(&probe, resolve).await;
        assert_eq!(resolved, Ok(Err(LookupError::PermanentResolverFailure)));
        let connect = Connect {
            address: SocketAddr::new(tests::STANDING, 443).to_string(),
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

/// The `[grants]` line that grants the probe tokens for [`AUDIENCE`].
fn audiences() -> String {
    format!("audiences = [\"{AUDIENCE}\"]")
}

#[test]
fn a_token_is_issued_by_the_lockets_relay_only_for_a_granted_audience() {
    each_seed(async || {
        let relayed = Locket {
            relay: Some(RELAY),
            ..locket()
        };
        let (sim, probe) = placed(relayed, &audiences()).await;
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

/// Returns the seed of `placement` in the canonical locket, derived from `sim`'s root.
fn seed(sim: &Sim, placement: &Placement) -> Seed<identity::Component> {
    let names = Names {
        locket: schema::test::LOCKET,
        host: placement.host.clone(),
    };
    let root = schema::test::root(sim.seed());
    Credential::new(&root, names, None)
        .seed()
        .component(&placement.component)
}

/// Returns whether the JWK `key` verifies `signature` (the ES256 `r` and `s`) over `data`.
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

/// Returns the probe's `sign` call that signs `data` with the key named `name`.
fn sign(name: &str, data: &[u8]) -> Sign {
    Sign {
        name: name.to_owned(),
        data: data.to_vec(),
    }
}

/// Returns the probe's `key` call for the key named `name`.
fn key(name: &str) -> Key {
    Key {
        name: name.to_owned(),
    }
}

#[test]
fn the_kernel_signs_by_name_with_the_callers_derived_key() {
    each_seed(async || {
        let (sim, probe) = started("").await;
        let named = seed(&sim, &probe).named_p256_key("example.org");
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
        let sim = Sim::builder(probing(locket(), [GUEST, CLOUD]))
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
        let tokens = identity::jwk(&seed(&sim, &probe).p256_key());
        let claims = Claims::new(
            format!("https://{RELAY}"),
            Principal::Component(probe.clone()).to_string(),
            AUDIENCE.to_owned(),
            0,
        );
        let signed = identity::token(&seed(&sim, &probe).p256_key(), &claims);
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

#[test]
fn the_shells_host_key_is_the_one_the_client_expects() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let shell = Placement {
            component: SHELL,
            host: GUEST,
        };
        let guest = sim.host(&GUEST);
        let written = sim
            .until(async || guest.state(SHELL.as_str()).remove(Path::new(HOST_KEY)))
            .await;
        let written = String::from_utf8(written).expect("PEM");
        let written = p256::SecretKey::from_pkcs8_pem(&written).expect("a P-256 key");
        let derived = seed(&sim, &shell).derive(Purpose::SshHost);
        assert_eq!(written.to_bytes().as_slice(), derived.as_slice());
    });
}
