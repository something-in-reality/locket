//! `locket run`: a shell or a program on a host, as the user, or as `root` with the locket's key.

use std::io::Write as _;

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _, stream};
use kernel::Message;
use schema::programs::Login;
use schema::wire::{Answer, Head, Request, Sender};
use schema::{Name, Request as _, native};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::oneshot;

use crate::files::Within;
use crate::line::Line;
use crate::machine::{Attached, Writer};
use crate::{Exit, Machine, Refusal, key};

pub(crate) async fn run(
    machine: &Machine,
    within: Within<'_>,
    host: &Name,
    program: Vec<String>,
    recover: bool,
) -> Result<Exit> {
    let Attached {
        screen,
        sizes,
        input,
        mut output,
        mut errors,
    } = machine.terminal.attach()?;
    let on_screen = screen.is_some();
    let (answered, begun) = oneshot::channel::<()>();
    // Nothing is read of the terminal before it passes on each key.
    let begun = begun.map(|_| stream::empty::<schema::Result<Bytes>>());
    let input = begun.flatten_stream().chain(input);
    let sizes = sizes.map(|size| Ok(Bytes::from(schema::encode(&size))));
    let request = Message::<Login> {
        value: Login { program, screen },
        streams: vec![input.boxed(), sizes.boxed()],
    };
    let unanswered = || format!("failed to log in to `{host}`");
    let (answer, recovering) = if recover {
        let (answer, endpoint) = recovery(machine, within, host, request).await?;
        (answer, Some(endpoint))
    } else {
        (machine.locketd().ask(None, Some(host), request).await, None)
    };
    let answer = answer.map_err(|error| anyhow!(error).context(unanswered()))?;
    let raw = on_screen.then(|| machine.terminal.raw()).transpose()?;
    let _ = answered.send(());
    let streams = <[_; 3]>::try_from(answer.streams);
    let streams = streams.map_err(|_| anyhow!("a login without its streams"));
    let [written, erred, mut ended] = streams.with_context(unanswered)?;
    tokio::join!(copy(written, &mut output), copy(erred, &mut errors));
    let ended = ended.next().await.context("a login without its end");
    drop(raw);
    if let Some(endpoint) = recovering {
        endpoint.close().await;
    }
    let ended = ended?.map_err(|error| anyhow!(error).context(format!("lost `{host}`")))?;
    Ok(Exit::Program(schema::decode(&ended)?))
}

type Answered = schema::Result<Message<<Login as schema::Request>::Response>>;

/// Sends `request` to `host` with the locket's key; the answer's streams need the endpoint.
async fn recovery(
    machine: &Machine,
    within: Within<'_>,
    host: &Name,
    request: Message<Login>,
) -> Result<(Answered, net::Endpoint)> {
    let root = key::read(machine)?;
    let said = within.directory.is_some() || within.locket.is_some();
    let own = machine.host_file()?.filter(|_| !said);
    let (locket, relay) = match own {
        Some(file) => (file.locket, file.relay),
        None => {
            let directory = within.find(machine)?;
            let locket = machine.nix().locket(&directory).await;
            let locket = locket.map_err(Refusal::Nix)?;
            (locket.name.clone(), locket.relay_url())
        }
    };
    let line = Line::status(
        "Recovering",
        format!("{host}: logging in as root, by the key of the locket {locket}"),
    );
    writeln!(machine.terminal.err(), "{line}")?;
    let seed = root.child(&locket);
    let endpoint = machine.kernels.endpoint(seed.endpoint_key(), relay).await?;
    let head = Head {
        serial: None,
        sender: Sender::Component(native::KERNEL),
        target: native::UNSAFE,
        interface: Login::INTERFACE,
        function: Login::FUNCTION.to_owned(),
    };
    let request = request.map(|run| {
        let values = schema::encode(&run);
        schema::encode(&Request { head, values })
    });
    let answered = async {
        let answer = endpoint.call(seed.child(host).id().into(), request).await?;
        let answer = answer.try_map(|value| schema::decode::<Answer>(&value))?;
        let answer = answer.try_map(|values| values)?;
        Ok(answer.try_map(|values| schema::decode(&values))?)
    };
    let answer = answered.await;
    Ok((answer, endpoint))
}

/// Writes each chunk as it arrives, until `from` ends or `to` is closed.
async fn copy(mut from: BoxStream<'static, schema::Result<Bytes>>, to: &mut Writer) {
    while let Ok(Some(chunk)) = from.try_next().await {
        if to.write_all(&chunk).await.is_err() || to.flush().await.is_err() {
            return;
        }
    }
}
