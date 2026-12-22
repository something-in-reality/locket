//! `run`: a shell on a host, or one program, in a session of the user's own.
//!
//! The command calls `locket:programs/login` through the kernel of the machine it runs on, which says
//! which user calls, so it needs no key and the host opens no other user's session. With
//! `--recover` it calls the host itself with the locket's key, which is `root` there, and which the
//! host answers whatever declaration it has.

use std::collections::BTreeMap;
use std::io::Write as _;

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _, stream};
use kernel::{Kernel, Message};
use schema::programs::Login;
use schema::{Name, native};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::oneshot;

use crate::line::Line;
use crate::machine::{Attached, Writer};
use crate::operator::{Operator, Within};
use crate::{Exit, Machine, key};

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
    within: &Within,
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
    let request = Message {
        value: Login { program, screen },
        streams: vec![input.boxed(), sizes.boxed()],
    };
    let unanswered = || format!("failed to log in to `{host}`");
    let (answer, recovering) = if recover {
        let kernel = recovery(machine, within, host).await?;
        let (sender, login) = (native::KERNEL, native::UNSAFE);
        let answer = kernel.request::<Login>(&sender, Some(host), &login, request);
        (answer.await, Some(kernel))
    } else {
        let connection = machine.local.connect().await;
        let connection = connection.context("failed to reach this machine's `locketd`")?;
        let answer = net::local::request(connection, Some(host), request);
        (answer.await, None)
    };
    let answer = answer.map_err(|error| anyhow!(error).context(unanswered()))?;
    let raw = on_screen.then(|| machine.terminal.raw()).transpose()?;
    answered.send(()).ok();
    let streams = <[_; 3]>::try_from(answer.streams);
    let streams = streams.map_err(|_| anyhow!("a login without its streams"));
    let [written, erred, mut ended] = streams.with_context(unanswered)?;
    tokio::join!(copy(written, &mut output), copy(erred, &mut errors));
    let ended = ended.next().await.context("a login without its end");
    drop(raw);
    if let Some(kernel) = recovering {
        kernel.stop().await;
    }
    let ended = ended?.map_err(|error| anyhow!(error).context(format!("lost `{host}`")))?;
    Ok(Exit::Program(schema::decode(&ended)?))
}

/// Says that the command logs in to `host` with the locket's key, and returns the operator's kernel,
/// which calls with it.
///
/// # Errors
///
/// Returns an error if the key cannot be read, the locket is not known, or the kernel does not start.
async fn recovery(machine: &Machine, within: &Within, host: &Name) -> Result<Kernel> {
    let root = key::read(machine)?;
    let address = within.address(machine).await?;
    let line = Line::status(
        "Recovering",
        format!(
            "{host}: logging in as root, by the key of the locket {}",
            address.locket
        ),
    );
    writeln!(machine.terminal.err(), "{line}")?;
    let operator = Operator::new(&root, address, machine);
    Ok(operator.kernel(BTreeMap::new()).await?.kernel)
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
