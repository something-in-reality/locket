//! `locket run`: a shell or a program on a host, as the user, or as `root` with the locket's key.

use std::io::Write as _;
use std::pin::pin;

use anyhow::{Result, anyhow};
use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _, stream};
use kernel::{Body, Message, body_of, items_of};
use schema::kernel::Exit as Ended;
use schema::programs::{Input, Login, Output};
use schema::wire::{Head, Request, Sender};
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
        input,
        mut output,
        mut errors,
    } = machine.terminal.attach()?;
    let on_screen = screen.is_some();
    let (answered, begun) = oneshot::channel::<()>();
    // Nothing is read of the terminal before it passes on each key.
    let begun = begun.map(|_| stream::empty::<schema::Result<Input>>());
    let request = Message::<Login> {
        value: Login { program, screen },
        body: body_of(begun.flatten_stream().chain(input)),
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
    let ended = shown(answer.body, &mut output, &mut errors).await;
    drop(raw);
    if let Some(endpoint) = recovering {
        endpoint.close().await;
    }
    let ended = ended.map_err(|error| anyhow!(error).context(format!("lost `{host}`")))?;
    Ok(Exit::Program(ended))
}

/// SIGPIPE, which ends a program that writes where nobody reads any more.
const PIPE: Ended = Ended::Signaled(13);

/// Writes what a program writes as it arrives, and returns how the program ended. Where nobody reads
/// that any more, the login ends as the program would.
async fn shown(body: Body, output: &mut Writer, errors: &mut Writer) -> schema::Result<Ended> {
    let mut items = pin!(items_of::<Output>(body));
    while let Some(item) = items.try_next().await? {
        let (to, bytes) = match item {
            Output::Stdout(bytes) => (&mut *output, bytes),
            Output::Stderr(bytes) => (&mut *errors, bytes),
            Output::Ended(ended) => return Ok(ended),
        };
        if to.write_all(&bytes).await.is_err() || to.flush().await.is_err() {
            return Ok(PIPE);
        }
    }
    Err(schema::Error::Retry("a login without its end".to_owned()))
}

type Answered = schema::Result<Message<<Login as schema::Request>::Response>>;

/// Sends `request` to `host` with the locket's key; the answer's body needs the endpoint.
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
    let request = request.map(|run| Request {
        head,
        values: schema::encode(&run),
    });
    let answered = async {
        let answer = endpoint.call(seed.child(host).id().into(), request).await?;
        Ok(answer.try_map(|values| schema::decode(&values))?)
    };
    let answer = answered.await;
    Ok((answer, endpoint))
}
