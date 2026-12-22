//! `run`: a shell on a host, or one program, in a session of the user's own.
//!
//! The command calls `locket:programs/login` through this machine's `locketd`, which says which user
//! calls, so it needs no key and the host opens no other user's session. With `--recover` it calls the
//! host itself with the locket's key, which is `root` there, and which the host answers whatever
//! declaration it has.

use std::io::Write as _;
use std::path::Path;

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

use crate::line::Line;
use crate::machine::{Attached, Writer};
use crate::{Exit, Machine, Refusal, files, key};

/// Runs `program` on `host` as the user who runs the command, or their shell where `program` is
/// empty, with this machine's terminal as its own, and returns how it ended. With `recover`, runs it
/// as `root`, by the locket's key.
///
/// The terminal passes on each key as it is typed once the host has answered, so an interrupt ends
/// the command until then, and is the program's from then on.
///
/// # Errors
///
/// Returns an error if this machine runs no kernel or the host does not answer, if the host refuses
/// the user, and if the connection is cut before the program ends.
pub(crate) async fn run(
    machine: &Machine,
    within: Option<&Path>,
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

/// What a host answers a login.
type Answered = schema::Result<Message<<Login as schema::Request>::Response>>;

/// Says that the command logs in to `host` with the locket's key, sends the host `request` with it, and
/// returns the answer, with the endpoint that carries its streams.
///
/// # Errors
///
/// Returns an error if the key cannot be read, the locket is not known, or the endpoint does not bind.
async fn recovery(
    machine: &Machine,
    within: Option<&Path>,
    host: &Name,
    request: Message<Login>,
) -> Result<(Answered, net::Endpoint)> {
    let root = key::read(machine)?;
    let (locket, relay) = match (within, machine.host_file()?) {
        (None, Some(file)) => (file.locket, file.relay),
        _ => {
            let directory = files::directory(machine, within)?;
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

/// Writes each chunk of `from` to `to` as it arrives, until `from` ends or `to` is closed, as by the
/// next program of a pipe. How the program ended says whether all of it arrived.
async fn copy(mut from: BoxStream<'static, schema::Result<Bytes>>, to: &mut Writer) {
    while let Ok(Some(chunk)) = from.try_next().await {
        if to.write_all(&chunk).await.is_err() || to.flush().await.is_err() {
            return;
        }
    }
}
