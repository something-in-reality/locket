//! A gateway that is a component: TLS and HTTP/1.1 and HTTP/2 in the guest, each request forwarded
//! through its imported `wasi:http/handler` to `service`, over real loopback TCP from a native
//! client.

use std::collections::BTreeSet;

use bytes::Bytes;
use reqwest::Version;
use tokio::sync::mpsc;

use super::{GATEWAY, Gateway, SITE};

/// Returns a native client of `gateway`'s [`SITE`] that trusts its authority and speaks `version`.
pub(crate) fn client(gateway: &Gateway, version: Version) -> reqwest::Client {
    super::ring();
    let authority = reqwest::Certificate::from_pem(gateway.pki.authority.as_bytes()).expect("PEM");
    let builder = reqwest::Client::builder()
        .tls_certs_only([authority])
        .resolve(SITE, ([127, 0, 0, 1], gateway.port).into());
    let builder = match version {
        Version::HTTP_2 => builder.http2_prior_knowledge(),
        _ => builder.http1_only(),
    };
    builder.build().expect("a client")
}

/// A request whose body is sent a chunk at a time as the test hands them over.
struct Streaming {
    chunks: mpsc::Sender<Bytes>,
    response: reqwest::Response,
    seen: String,
}

impl Streaming {
    async fn start(client: &reqwest::Client, port: u16) -> Streaming {
        let (chunks, received) = mpsc::channel::<Bytes>(1);
        let frames = futures::stream::unfold(received, |mut received| async move {
            let chunk = received.recv().await?;
            Some((Ok::<_, std::io::Error>(chunk), received))
        });
        let response = client
            .post(format!("https://{SITE}:{port}/echo"))
            .body(reqwest::Body::wrap_stream(frames))
            .send();
        let response = super::within(10, response)
            .await
            .expect("the gateway answers");
        assert_eq!(response.status(), 200);
        Streaming {
            chunks,
            response,
            seen: String::new(),
        }
    }

    /// Reads the response until what it has read ends with `until`.
    async fn read_until(&mut self, until: &str) {
        while !self.seen.ends_with(until) {
            let chunk = super::within(10, self.response.chunk())
                .await
                .expect("a body");
            let chunk = chunk.expect("not ended");
            self.seen
                .push_str(std::str::from_utf8(&chunk).expect("text"));
        }
    }

    /// Sends each of `chunks` and reads it echoed before sending the next; ends the body.
    async fn echo(mut self, chunks: &[&str]) -> String {
        for chunk in chunks {
            self.chunks
                .send(Bytes::from(chunk.to_string()))
                .await
                .expect("the body is read");
            self.read_until(chunk).await;
        }
        drop(self.chunks);
        let rest = super::within(10, self.response.bytes())
            .await
            .expect("the body ends");
        assert!(rest.is_empty());
        self.seen
    }
}

/// Returns the count `service` states in a line it answered.
fn answered(line: &str) -> u32 {
    let count = line.trim_end().rsplit_once("answered=").expect("a count").1;
    count
        .lines()
        .next()
        .expect("a line")
        .parse()
        .expect("a number")
}

// An HTTPS/1.1 request and an HTTP/2 request, each with a body streaming both ways: each chunk the
// client sends is echoed back by `service` before the client sends the next.
#[tokio::test(flavor = "multi_thread")]
async fn https_and_http2_stream_both_ways_through_the_gateway() {
    let gateway = super::gateway(&[], Vec::new(), Default::default()).await;
    for version in [Version::HTTP_11, Version::HTTP_2] {
        let client = client(&gateway, version);
        let mut streaming = Streaming::start(&client, gateway.port).await;
        assert_eq!(streaming.response.version(), version);
        streaming.read_until("\n").await;
        assert!(
            streaming.seen.starts_with(&format!("caller={GATEWAY} ")),
            "{}",
            streaming.seen
        );
        let seen = streaming.echo(&["one;", "two;", "three;"]).await;
        assert!(seen.ends_with("\none;two;three;"), "{seen}");
    }
}

// One gateway instance serves many connections at once: while one request's body is held open,
// sixteen more, on connections of their own and both versions, are answered; then the first ends.
#[tokio::test(flavor = "multi_thread")]
async fn one_instance_serves_connections_concurrently() {
    let gateway = super::gateway(&[], Vec::new(), Default::default()).await;
    let held = client(&gateway, Version::HTTP_2);
    let mut held = Streaming::start(&held, gateway.port).await;
    held.read_until("\n").await;

    let requests = (0..16).map(|index| {
        let version = if index % 2 == 0 {
            Version::HTTP_11
        } else {
            Version::HTTP_2
        };
        let client = client(&gateway, version);
        let port = gateway.port;
        async move {
            let response = client
                .post(format!("https://{SITE}:{port}/echo"))
                .body("x")
                .send()
                .await;
            let response = response.expect("the gateway answers");
            assert_eq!(response.version(), version);
            response.text().await.expect("a body")
        }
    });
    let lines = super::within(30, futures::future::join_all(requests)).await;
    let counts: BTreeSet<u32> = lines.iter().map(|line| answered(line)).collect();
    assert_eq!(counts.len(), 16, "{lines:?}");

    let seen = held.echo(&["still;", "open;"]).await;
    assert!(seen.ends_with("still;open;"));
}
