//! Sign-in, mail and secrets on the test locket, each test named as the rule it states.
//!
//! `edge` and `west` run `authentication` at [`SIGN_IN`], the locket's issuer; `edge` also runs
//! the example `site` at [`APP`] (with `prover`, which it imports) for [`ALICE`] alone, `resend`,
//! whose vendor the test stands in for, and `secrets`. `store` is the store host, and `log` and
//! `blob` run on all three. `authentication`'s access lists [`BOB`] beside the public, so a link
//! may be mailed to him. The test publishes each declaration on `locket:declaration@1`, as the
//! command does. Each component is declared with the memory, grants and topics its
//! `component.toml` states; the components are built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures::future::BoxFuture;
use http::header::{AUTHORIZATION, CONTENT_TYPE, SET_COOKIE};
use http::{HeaderMap, StatusCode};
use http_body_util::{BodyExt as _, Full};
use identity::{Locket as Level, Name, Seed};
use kernel::Native;
use kernel::test::Locket;
use locket::declaration::{Access, Declaration, Issuer, Setting, Signed, Use, World};
use locket::interface::HTTP_HANDLER;
use locket::log::DeadLetter;
use locket::mail::Message;
use locket::{Error, Event as _, Principal, native};
use log::{Offset, Put, Topic};
use manifest::Requirements;

/// A host at the edge.
const EDGE: &str = "edge";

/// The other host at the edge.
const WEST: &str = "west";

/// The store host.
const STORE: &str = "store";

/// The hosts.
const HOSTS: [&str; 3] = [EDGE, WEST, STORE];

/// The test's own component, on [`EDGE`] and [`WEST`].
const TEST: &str = "test";

/// The component that signs people in.
const AUTHENTICATION: &str = "authentication";

/// The name `authentication` serves.
const SIGN_IN: &str = "sign-in.example.org";

/// The name `site` serves, which [`ALICE`] alone may open.
const APP: &str = "app.example.org";

/// The domain whose names the session cookie goes to.
const DOMAIN: &str = "example.org";

/// The person `site` lists.
const ALICE: &str = "alice@example.org";

/// A person `authentication` lists and `site` does not, to whom the vendor refuses to send.
const BOB: &str = "bob@example.org";

/// A person no component lists.
const CAROL: &str = "carol@example.org";

/// A response: its status, its headers and its body.
type Answer = (StatusCode, HeaderMap, Bytes);

/// A request the vendor was sent: its idempotency key, its recipients, and whether it was
/// refused.
type Sent = (String, Vec<String>, bool);

/// A test locket running sign-in, each host's `log`, and what the vendor was sent.
struct Test {
    locket: Locket,
    logs: BTreeMap<String, log::native::Component>,
    /// The declaration the hosts were last handed.
    declaration: Declaration,
    sent: Arc<Mutex<Vec<Sent>>>,
    _directory: tempfile::TempDir,
}

/// The test's own component: it imports `wasi:http/handler`, as `reverse-proxy` does, reads
/// `locket:mail@1` and `locket:dead-letter@1`, and publishes the declaration.
struct Edge;

impl Native for Edge {
    fn name(&self) -> &str {
        TEST
    }

    fn handle(
        &self,
        _: Principal,
        _: kernel::Message,
    ) -> BoxFuture<'static, locket::Result<kernel::Message>> {
        Box::pin(async { Err(Error::Reject("the test exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the file of the built component `name`.
fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{name}.wasm"))
}

/// Returns what the `component.toml` in `directory`, of the tree, states.
fn requirements(directory: &str) -> Requirements {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(directory)
        .join(Requirements::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    Requirements::parse(&text).unwrap_or_else(|error| panic!("`{directory}`: {error}"))
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Returns `text` as a name of the key's derivations.
fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Returns `name` as a topic.
fn topic(name: &str) -> Topic {
    name.parse().expect("the contract's topics are topics")
}

/// Answers the vendor's request `request`, recording it in `sent`: an email to [`BOB`] is refused
/// as Resend refuses an invalid one, and any other sent.
fn vendor(sent: &Mutex<Vec<Sent>>, request: &http::Request<Bytes>) -> http::Response<Bytes> {
    let key = request.headers().get("idempotency-key");
    let key = key.and_then(|key| key.to_str().ok()).unwrap_or_default();
    let email: serde_json::Value = serde_json::from_slice(request.body()).unwrap_or_default();
    let to: Vec<String> = email["to"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|to| to.as_str().map(str::to_owned))
        .collect();
    let refused = to.iter().any(|to| to == BOB);
    let (status, body) = if refused {
        let body =
            r#"{"statusCode":422,"message":"Invalid `to` field.","name":"validation_error"}"#;
        (StatusCode::UNPROCESSABLE_ENTITY, body)
    } else {
        (
            StatusCode::OK,
            r#"{"id":"49a3999c-0ce1-4ea6-ab68-afcd6dc2e794"}"#,
        )
    };
    sent.lock()
        .expect("the record is whole")
        .push((key.to_owned(), to, refused));
    let mut response = http::Response::new(Bytes::from(body));
    *response.status_mut() = status;
    response
}

/// Returns the running locket, `authentication` its issuer.
async fn built() -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let logs: BTreeMap<String, log::native::Component> = HOSTS
        .iter()
        .map(|&host| {
            let log = log::native::Component::new(host, directory.path().join(host), now);
            (host.to_owned(), log)
        })
        .collect();
    let (made, held) = (logs.clone(), logs.clone());
    let edge = World {
        imports: vec![HTTP_HANDLER.into()],
        exports: Vec::new(),
    };
    let uses = |how: Use| BTreeSet::from([how]);
    let topics = BTreeMap::from([
        (Message::TOPIC.to_owned(), uses(Use::Read)),
        (DeadLetter::TOPIC.to_owned(), uses(Use::Read)),
        (Signed::TOPIC.to_owned(), uses(Use::Produce)),
    ]);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let recorded = sent.clone();
    let mut builder = Locket::builder()
        .seed(12)
        .host(EDGE)
        .host(WEST)
        .host(STORE)
        .stores(&[STORE])
        .native(&HOSTS, native::log(), move |host: &str| made[host].clone())
        .native(&HOSTS, native::blob(), move |host: &str| {
            blob::Component::new(host, held[host].log())
        })
        .native(&[EDGE, WEST], edge, |_: &str| Edge)
        .edit(TEST, move |test| test.grants.topics = topics)
        .vendor(resend::HOST, move |request| {
            let answer = vendor(&recorded, &request);
            async move { answer }
        });
    let placed: [(&str, &str, &[&str]); 5] = [
        (AUTHENTICATION, "components/authentication", &[EDGE, WEST]),
        ("resend", "components/resend", &[EDGE]),
        ("secrets", "components/secrets", &[EDGE]),
        ("site", "examples/site", &[EDGE]),
        ("prover", "examples/prover", &[EDGE]),
    ];
    for (component, directory, hosts) in placed {
        let requirements = requirements(directory);
        for (topic, &keep) in &requirements.topics {
            builder = builder.topic(topic, keep);
        }
        builder = builder.component(component, wasm(component), hosts).edit(
            component,
            move |component| {
                component.memory = requirements.memory;
                component.grants = requirements.grants;
            },
        );
    }
    let value = |value: &str| Setting::Value(value.into());
    let settings = BTreeMap::from([
        (
            authentication::FROM.to_owned(),
            value("sign-in@example.org"),
        ),
        (authentication::DOMAIN.to_owned(), value(DOMAIN)),
    ]);
    builder = builder
        .edit(AUTHENTICATION, |component| {
            component.names = vec![SIGN_IN.into()];
            component.access = vec![Access::Public, Access::Address(BOB.into())];
            component.settings = settings;
        })
        .edit("resend", move |component| {
            component.settings = BTreeMap::from([(resend::TOKEN.to_owned(), value("re_test"))]);
        })
        .edit("site", |site| {
            site.names = vec![APP.into()];
            site.access = vec![Access::Address(ALICE.into())];
        });
    let locket = builder.build().await;
    let mut test = Test {
        declaration: locket.declaration().clone(),
        locket,
        logs,
        sent,
        _directory: directory,
    };
    let keys = vec![test.issuer(EDGE), test.issuer(WEST)];
    test.declare(|declaration| {
        declaration.issuer = Some(Issuer {
            component: AUTHENTICATION.into(),
            keys,
        });
    })
    .await;
    within(60, test.locket.running()).await;
    test
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns what `attempt` returns once it is `Ok`, trying again for a minute.
async fn until<T, E: Debug, F: Future<Output = Result<T, E>>>(mut attempt: impl FnMut() -> F) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "still failing: {error:?}"
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns what `read` returns once `holds` is true of it, reading again for a minute.
async fn once<T: Debug, F: Future<Output = T>>(
    mut read: impl FnMut() -> F,
    holds: impl Fn(&T) -> bool,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let read = read().await;
        if holds(&read) {
            return read;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never held: {read:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns the token the `Set-Cookie` of `headers` carries in [`locket::SESSION`].
fn session(headers: &HeaderMap) -> Option<String> {
    headers.get_all(SET_COOKIE).iter().find_map(|cookie| {
        let cookie = cookie.to_str().ok()?;
        let (pair, _) = cookie.split_once(';').unwrap_or((cookie, ""));
        let (name, token) = pair.split_once('=')?;
        (name == locket::SESSION).then(|| token.to_owned())
    })
}

impl Test {
    /// Returns the seed of the host `host`, which the test locket's root derives.
    fn host(&self, host: &str) -> Seed<identity::Host> {
        let locket: Seed<Level> = self.locket.root().child(&name(kernel::test::NAME));
        locket.child(&name(host))
    }

    /// Returns the public key `authentication` signs tokens with on `host`.
    fn issuer(&self, host: &str) -> [u8; 32] {
        let seed = self.host(host).component(&name(AUTHENTICATION));
        *seed.endpoint_key().public().as_bytes()
    }

    /// Returns the directory of [`EDGE`] that `secrets` is granted.
    fn secrets(&self) -> PathBuf {
        let granted = requirements("components/secrets").grants.filesystem;
        let (path, _) = granted
            .first_key_value()
            .expect("`secrets` is granted a directory");
        self.locket
            .directories(EDGE)
            .root
            .join(path.trim_start_matches('/'))
    }

    /// Hands every host the declaration `edit` makes of the last one, its serial one above, and
    /// publishes it on `locket:declaration@1`.
    async fn declare(&mut self, edit: impl FnOnce(&mut Declaration)) {
        edit(&mut self.declaration);
        self.declaration.serial += 1;
        self.locket.declare(&self.declaration);
        self.publish(&self.locket.sign(&self.declaration)).await;
    }

    /// Publishes `signed` on `locket:declaration@1`, as the command does.
    async fn publish(&self, signed: &Signed) {
        let signed = locket::encode(signed);
        let log = self.logs[EDGE].log();
        let put = || Put {
            topic: topic(Signed::TOPIC),
            key: None,
            value: Some(signed.clone()),
            when: None,
        };
        until(|| log.append(TEST, vec![put()])).await;
    }

    /// Sends `request` with `body` from the edge of `host`, from the holder of `token` where one
    /// is named.
    async fn send(
        &self,
        host: &str,
        request: http::request::Builder,
        body: Bytes,
        token: Option<&str>,
    ) -> Answer {
        let request = match token {
            Some(token) => request.header(AUTHORIZATION, format!("Bearer {token}")),
            None => request,
        };
        let body = Full::new(body)
            .map_err(|never| match never {})
            .boxed_unsync();
        let request = request.body(body).expect("the request is whole");
        let response = within(60, self.locket.http(host, request)).await;
        let (parts, body) = response.into_parts();
        let body = within(60, body.collect())
            .await
            .expect("the body is read")
            .to_bytes();
        (parts.status, parts.headers, body)
    }

    /// Posts the form of `fields` to `path` of [`SIGN_IN`], from the edge of `host`.
    async fn post(&self, host: &str, path: &str, fields: &[(&str, &str)]) -> Answer {
        let request = http::Request::post(format!("http://{SIGN_IN}{path}"))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        let form = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        self.send(host, request, Bytes::from(form), None).await
    }

    /// Asks for a link for `address`, at [`EDGE`].
    async fn ask(&self, address: &str) -> Answer {
        self.post(EDGE, "/", &[("address", address)]).await
    }

    /// Uses the link whose token is `token` at `host`, as its page's button does.
    async fn follow(&self, host: &str, token: &str) -> Answer {
        let path = authentication::link::PATH;
        self.post(host, path, &[("token", token)]).await
    }

    /// Gets `/` of [`APP`] with `token` as the bearer token, where there is one.
    async fn open(&self, token: Option<&str>) -> Answer {
        let request = http::Request::get(format!("http://{APP}/"));
        self.send(EDGE, request, Bytes::new(), token).await
    }

    /// Returns the value of every event of `name`, in order.
    async fn events(&self, name: &str) -> Vec<Vec<u8>> {
        let (log, topic) = (self.logs[EDGE].log(), topic(name));
        let events = until(|| log.range(TEST, &topic, Offset::from(0), 256)).await;
        events.into_iter().filter_map(|event| event.value).collect()
    }

    /// Returns every message on `locket:mail@1`, in order.
    async fn mail(&self) -> Vec<Message> {
        let events = self.events(Message::TOPIC).await;
        let decode = |value: Vec<u8>| locket::decode(&value).expect("a message");
        events.into_iter().map(decode).collect()
    }

    /// Returns every event of `locket:dead-letter@1`, in order.
    async fn dead(&self) -> Vec<DeadLetter> {
        let events = self.events(DeadLetter::TOPIC).await;
        let decode = |value: Vec<u8>| locket::decode(&value).expect("a dead letter");
        events.into_iter().map(decode).collect()
    }

    /// Returns what the vendor was sent, in order.
    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().expect("the record is whole").clone()
    }

    /// Returns the token of the link mailed to `address`, once one is.
    async fn link(&self, address: &str) -> String {
        let to = |message: &Message| message.to == [address];
        let mail = once(|| self.mail(), |mail| mail.iter().any(to)).await;
        let message = mail.iter().find(|message| to(message));
        let message = message.expect("a message to the address");
        let link = message
            .text
            .split_whitespace()
            .find(|word| word.starts_with("https://"))
            .expect("the message holds a link");
        let link = url::Url::parse(link).expect("the link is a URL");
        assert_eq!(link.host_str(), Some(SIGN_IN));
        let token = link.query_pairs().find(|(name, _)| name == "token");
        token.expect("the link carries a token").1.into_owned()
    }

    /// Signs `address` in through its link, and returns the token the link gives.
    async fn sign_in(&self, address: &str) -> String {
        assert_eq!(self.ask(address).await.0, StatusCode::OK);
        let token = self.link(address).await;
        let (status, headers, _) = self.follow(EDGE, &token).await;
        assert_eq!(status, StatusCode::OK);
        session(&headers).expect("the link gives a token")
    }

    /// Returns each file of the directory `secrets` is granted, and its content.
    async fn placed(&self) -> BTreeMap<String, String> {
        let entries = std::fs::read_dir(self.secrets()).expect("the directory reads");
        entries
            .map(|entry| {
                let entry = entry.expect("an entry");
                let name = entry.file_name().into_string().expect("a UTF-8 name");
                let content = std::fs::read_to_string(entry.path()).expect("the file reads");
                (name, content)
            })
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_asks_for_a_link_is_mailed_one_and_the_link_gives_a_token_the_kernel_admits_to_a_name_whose_access_lists_them()
 {
    let test = built().await;
    let (status, _, page) = test.ask(ALICE).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page, authentication::page::sent(ALICE).into_bytes());
    let token = test.link(ALICE).await;
    let (status, headers, page) = test.follow(EDGE, &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page, authentication::page::signed_in(ALICE).into_bytes());
    let session = session(&headers).expect("the link gives a token");
    let (status, _, page) = test.open(Some(&session)).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&page);
    assert!(
        page.contains("You are <code>person:alice@example.org</code>."),
        "{page}"
    );
    assert_eq!(test.open(None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        test.open(Some(&token)).await.0,
        StatusCode::UNAUTHORIZED,
        "a link's token is no person's"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_used_twice_is_refused_the_second_time() {
    let test = built().await;
    assert_eq!(test.ask(ALICE).await.0, StatusCode::OK);
    let token = test.link(ALICE).await;
    let (status, headers, _) = test.follow(EDGE, &token).await;
    assert_eq!(status, StatusCode::OK);
    assert!(session(&headers).is_some(), "the first use gives a token");
    let (status, headers, page) = test.follow(EDGE, &token).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(session(&headers), None, "the second use gives none");
    assert_eq!(page, authentication::page::refused().into_bytes());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_for_an_address_no_access_lists_is_not_mailed_and_the_page_is_the_same() {
    let test = built().await;
    let (status, _, page) = test.ask(CAROL).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page, authentication::page::sent(CAROL).into_bytes());
    assert_eq!(test.ask(ALICE).await.0, StatusCode::OK);
    test.link(ALICE).await;
    let mail = test.mail().await;
    assert!(mail.iter().all(|message| message.to != [CAROL]), "{mail:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declaration_on_the_topic_the_locket_s_key_did_not_sign_is_not_believed() {
    let mut test = built().await;
    let list_carol = |declaration: &mut Declaration| {
        let site = declaration
            .components
            .get_mut("site")
            .expect("`site` is placed");
        site.access.push(Access::Address(CAROL.into()));
    };
    let mut forged = test.declaration.clone();
    list_carol(&mut forged);
    forged.serial += 1;
    let other = Seed::<identity::Root>::from_hex(&"08".repeat(32)).expect("a seed");
    let other: Seed<Level> = other.child(&name(kernel::test::NAME));
    let bytes = locket::encode(&forged);
    let signature = other.sign(&bytes).to_bytes().to_vec();
    test.publish(&Signed {
        declaration: bytes,
        signature,
    })
    .await;
    let (status, _, page) = test.ask(CAROL).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page, authentication::page::sent(CAROL).into_bytes());
    let mail = test.mail().await;
    assert!(mail.iter().all(|message| message.to != [CAROL]), "{mail:?}");
    test.declare(list_carol).await;
    assert_eq!(test.ask(CAROL).await.0, StatusCode::OK);
    test.link(CAROL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_for_one_address_does_not_open_a_name_that_lists_another() {
    let test = built().await;
    let bob = test.sign_in(BOB).await;
    assert_eq!(test.open(Some(&bob)).await.0, StatusCode::FORBIDDEN);
    let alice = test.sign_in(ALICE).await;
    assert_eq!(test.open(Some(&alice)).await.0, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_mailed_by_authentication_on_one_host_is_used_on_another() {
    let test = built().await;
    assert_eq!(test.ask(ALICE).await.0, StatusCode::OK);
    let token = test.link(ALICE).await;
    let (status, headers, _) = test.follow(WEST, &token).await;
    assert_eq!(status, StatusCode::OK);
    let session = session(&headers).expect("the link gives a token on the other host");
    assert_eq!(test.open(Some(&session)).await.0, StatusCode::OK);
    assert_eq!(
        test.follow(EDGE, &token).await.0,
        StatusCode::FORBIDDEN,
        "used once, on either host"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn resend_sends_each_message_of_locket_mail_once_to_the_vendor_and_a_message_the_vendor_refuses_is_recorded_on_locket_dead_letter()
 {
    let test = built().await;
    assert_eq!(test.ask(BOB).await.0, StatusCode::OK);
    assert_eq!(test.ask(ALICE).await.0, StatusCode::OK);
    let dead = once(|| test.dead(), |dead| !dead.is_empty()).await;
    assert_eq!(dead.len(), 1, "{dead:?}");
    assert_eq!(
        (dead[0].consumer.as_str(), dead[0].topic.as_str()),
        ("resend", Message::TOPIC)
    );
    let accepted = |sent: &Vec<Sent>| -> Vec<Sent> {
        sent.iter()
            .filter(|(_, _, refused)| !refused)
            .cloned()
            .collect()
    };
    once(|| async { test.sent() }, |sent| !accepted(sent).is_empty()).await;
    let sent = test.sent();
    let accepted = accepted(&sent);
    assert_eq!(accepted.len(), 1, "{sent:?}");
    assert_eq!(accepted[0].1, [ALICE]);
    let keys: BTreeSet<&str> = sent.iter().map(|(key, ..)| key.as_str()).collect();
    assert_eq!(
        keys.len(),
        2,
        "one idempotency key for each message: {sent:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_writes_each_setting_as_a_file_a_sealed_one_opened_and_removes_the_file_of_a_setting_the_next_declaration_lacks()
 {
    let mut test = built().await;
    let sealed = kernel::setting::seal(&test.host(EDGE), "secrets", "token", "re_123");
    test.declare(|declaration| {
        let secrets = declaration
            .components
            .get_mut("secrets")
            .expect("`secrets` is placed");
        secrets.settings = BTreeMap::from([
            ("greeting".to_owned(), Setting::Value("hello".into())),
            (
                "token".to_owned(),
                Setting::Sealed(BTreeMap::from([(EDGE.to_owned(), sealed)])),
            ),
        ]);
    })
    .await;
    let expected = BTreeMap::from([
        ("greeting".to_owned(), "hello".to_owned()),
        ("token".to_owned(), "re_123".to_owned()),
    ]);
    once(|| test.placed(), |placed| *placed == expected).await;
    test.declare(|declaration| {
        let secrets = declaration
            .components
            .get_mut("secrets")
            .expect("`secrets` is placed");
        secrets.settings.remove("greeting");
    })
    .await;
    let expected = BTreeMap::from([("token".to_owned(), "re_123".to_owned())]);
    once(|| test.placed(), |placed| *placed == expected).await;
}
