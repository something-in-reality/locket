//! The network and the programs of the host, as its apps use them.

use std::io;

use bytes::Bytes;
use http::{Request, Response};
use http_body_util::BodyExt;
use jiff::Timestamp;
use locket_core::{Command, Output};
use locket_runtime::{KEPT, Outside};
use tokio::process;

use crate::process::run;

/// The network, the programs, the clock and the randomness of the host.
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
    async fn send(&self, request: Request<Bytes>) -> io::Result<Response<Bytes>> {
        let request = request.try_into().map_err(io::Error::other)?;
        let response = self.0.execute(request).await.map_err(io::Error::other)?;
        let (head, body) = Response::from(response).into_parts();
        let body = body.collect().await.map_err(io::Error::other)?;
        Ok(Response::from_parts(head, body.to_bytes()))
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
