//! The network and the programs of the host, as its apps use them.

use std::io;

use http::{Request, Response};
use http_body_util::BodyExt;
use jiff::Timestamp;
use locket_core::{Command, Output};
use locket_runtime::{Body, KEPT, Outside};
use tokio::process;

use crate::process::run;

/// The network, the programs, the clock and the randomness of the host.
#[derive(Clone)]
pub(crate) struct Internet(reqwest::Client);

impl Internet {
    // r[effect.credential]
    /// Creates a client that follows no redirect, as its target could have another origin.
    pub(crate) fn new() -> reqwest::Result<Self> {
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        Ok(Self(client.build()?))
    }
}

impl Outside for Internet {
    async fn send(&self, request: Request<Body>) -> io::Result<Response<Body>> {
        let request = request
            .map(|body| reqwest::Body::wrap_stream(body.into_data_stream()))
            .try_into()
            .map_err(io::Error::other)?;
        let response = self.0.execute(request).await.map_err(io::Error::other)?;
        Ok(Response::from(response).map(|body| Body::new(body.map_err(io::Error::other))))
    }

    async fn run(&self, Command { program, arguments, input }: Command) -> Output {
        match run(process::Command::new(program).args(arguments), &input[..], KEPT as u64).await {
            Ok(it) => Output { status: it.status.code(), stdout: it.stdout, stderr: it.stderr },
            Err(error) => {
                Output { status: None, stdout: Vec::new(), stderr: error.to_string().into() }
            }
        }
    }

    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn seed(&self) -> [u8; 32] {
        rand::random()
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::StreamBody;
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpListener,
    };

    use super::*;

    #[tokio::test]
    async fn the_length_of_a_streamed_body_is_that_of_the_header() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let service = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            while !received.ends_with(b"onetwo") {
                assert!(stream.read_buf(&mut received).await.unwrap() > 0);
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 4\r\n\r\ndone").await.unwrap();
            String::from_utf8(received).unwrap()
        };
        let parts = ["one", "two"].map(|part| Ok(http_body::Frame::data(part.into())));
        let request = Request::post(format!("http://{address}/")).header("content-length", 6);
        let body = Body::new(StreamBody::new(futures::stream::iter(parts)));
        let internet = Internet::new().unwrap();
        let (received, response) =
            tokio::join!(service, internet.send(request.body(body).unwrap()));
        assert!(received.contains("content-length: 6\r\n"), "{received}");
        assert!(!received.contains("chunked"), "{received}");
        let body = response.unwrap().into_body().collect().await.unwrap();
        assert_eq!(body.to_bytes(), "done");
    }
}
