//! `locket deploy` and `locket diff`: the locket's files evaluated by `deploy` in the operator's
//! kernel, the declaration's changes shown, and on confirmation the declaration published and
//! followed until every host runs it.

use std::io::{self, BufRead as _, IsTerminal as _, Write};
use std::path::Path;

use anyhow::{Context as _, Result, bail, ensure};
use locket::declaration::Declaration;
use locket::{Blob, Event as _, Request as _, blob, deploy};

use crate::operator::{self, BLOB, DEPLOY, Operator, Own, Shipped};
use crate::{follow, key, render};

/// How a deploy runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Options {
    /// Stops once the changes are shown.
    pub(crate) diff: bool,
    /// Publishes without asking.
    pub(crate) yes: bool,
}

/// Deploys the locket in `directory`: starts the operator's kernel and runs [`deploy`] in it,
/// writing to standard output.
///
/// # Errors
///
/// Returns an error where a step fails.
pub(crate) async fn run(directory: &Path, options: &Options) -> Result<()> {
    let directory = std::fs::canonicalize(directory)
        .with_context(|| format!("failed to read `{}`", directory.display()))?;
    let manifest = operator::manifest(&directory)?;
    let root = key::read()?;
    let key = std::fs::canonicalize(key::path()?).context("failed to read the key")?;
    let (own, wasm) = Own::new(&Shipped::new()?, &directory, &key)?;
    let locket = manifest.name.as_str();
    let state = operator::state(locket)?;
    let started = operator::start(root.child(&manifest.name), Some(state), wasm).await?;
    let mut out = anstream::stdout();
    deploy(&started.kernel, locket, &own, options, ask, &mut out).await
}

/// Deploys the locket `locket` through `operator`, which runs `own`: evaluates its files, shows
/// the declaration's changes against the newest on its topic, and unless `options` asks for the
/// changes alone, on `confirm` publishes it and follows each host until it runs it.
///
/// # Errors
///
/// Returns an error where a step fails, a build fails or a switch reverts.
pub(crate) async fn deploy<O: Operator>(
    operator: &O,
    locket: &str,
    own: &Own,
    options: &Options,
    confirm: impl FnOnce() -> Result<bool>,
    out: &mut impl Write,
) -> Result<()> {
    operator.declare(own.over(&operator::empty(locket)));
    operator::ready(operator, own).await?;
    let declaration = evaluate(operator).await?;
    operator.declare(own.over(&declaration));
    let newest = operator
        .get::<Declaration>(&())
        .await
        .context("failed to read the newest declaration")?;
    let newest_value = newest.as_ref().and_then(|record| record.value.as_ref());
    for line in render::changes(newest_value, &declaration) {
        writeln!(out, "{line}")?;
    }
    if options.diff {
        return Ok(());
    }
    let published = match newest {
        Some(record) if record.value.as_ref() == Some(&declaration) => record.offset,
        _ => {
            if !options.yes && !confirm()? {
                writeln!(out, "not published")?;
                return Ok(());
            }
            copy(operator, &declaration, out).await?;
            publish(operator, &declaration, out).await?
        }
    };
    follow::follow(operator, &declaration, published, out).await
}

/// Asks at the terminal whether to publish.
///
/// # Errors
///
/// Returns an error where standard input is no terminal, or does not read.
fn ask() -> Result<bool> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        bail!("no terminal to confirm at: pass `--yes` to publish");
    }
    anstream::eprint!("publish the declaration? [y/N] ");
    let mut answer = String::new();
    stdin
        .lock()
        .read_line(&mut answer)
        .context("failed to read the answer")?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// Has `deploy` evaluate the locket's files, and returns the declaration.
async fn evaluate<O: Operator>(operator: &O) -> Result<Declaration> {
    let evaluated = operator
        .send_to(DEPLOY, None, &deploy::Request::Evaluate)
        .await
        .context("failed to evaluate the locket's files")?;
    match evaluated {
        deploy::Response::Evaluated { declaration, .. } => Ok(*declaration),
        _ => bail!("unexpected response of `{DEPLOY}`"),
    }
}

/// Has `deploy` publish `declaration`, and returns its offset.
async fn publish<O: Operator>(
    operator: &O,
    declaration: &Declaration,
    out: &mut impl Write,
) -> Result<u64> {
    let request = deploy::Request::Publish(Box::new(declaration.clone()));
    let published = operator
        .send_to(DEPLOY, None, &request)
        .await
        .context("failed to publish the declaration")?;
    let deploy::Response::Published(offset) = published else {
        bail!("unexpected response of `{DEPLOY}`");
    };
    writeln!(out, "published the declaration at offset {offset}")?;
    Ok(offset)
}

/// Copies each blob `declaration` names from the operator's `blob` to the locket's, where the
/// locket's lacks it.
async fn copy<O: Operator>(
    operator: &O,
    declaration: &Declaration,
    out: &mut impl Write,
) -> Result<()> {
    let Some(name) = declaration.handler(blob::Request::PACKAGE) else {
        return Ok(());
    };
    let Some(host) = declaration.host(name, "") else {
        return Ok(());
    };
    let mut blobs = declaration.blobs();
    blobs.sort();
    blobs.dedup();
    let mut copied = 0;
    for blob in &blobs {
        let one = copy_one(operator, name, host, blob).await;
        if one.with_context(|| format!("failed to copy blob {} to `{name}` on `{host}`", blob.hash))? {
            copied += 1;
        }
    }
    if copied > 0 {
        let blobs = render::counted(copied, "blob");
        writeln!(out, "copied {blobs} to `{name}` on `{host}`")?;
    }
    Ok(())
}

/// Copies `blob` from the operator's `blob` to the component `name` on `host`, where it lacks
/// it; returns whether it did.
async fn copy_one<O: Operator>(operator: &O, name: &str, host: &str, blob: &Blob) -> Result<bool> {
    let to = Some(host);
    if let blob::Response::Stat(Some(_)) = operator.send_to(name, to, &blob::Request::Stat(blob.hash)).await? {
        return Ok(false);
    }
    let blob::Response::Upload(upload) = operator.send_to(name, to, &blob::Request::Begin).await?
    else {
        bail!("unexpected response of `{BLOB}`");
    };
    let mut offset = 0;
    while offset < blob.size {
        let read = blob::Request::Read {
            hash: blob.hash,
            offset,
            len: blob::CHUNK,
        };
        let blob::Response::Bytes(bytes) = operator.send_to(name, None, &read).await? else {
            bail!("unexpected response of `{BLOB}`");
        };
        ensure!(!bytes.is_empty(), "the operator's blob ends at byte {offset} of {}", blob.size);
        let append = blob::Request::Append {
            upload,
            offset,
            bytes,
        };
        let blob::Response::Size(size) = operator.send_to(name, to, &append).await? else {
            bail!("unexpected response of `{BLOB}`");
        };
        offset = size;
    }
    let commit = blob::Request::Commit {
        upload,
        media_type: blob.media_type.clone(),
    };
    let blob::Response::Blob(copied) = operator.send_to(name, to, &commit).await? else {
        bail!("unexpected response of `{BLOB}`");
    };
    ensure!(copied.hash == blob.hash, "the content copied is not blob {}", blob.hash);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use kernel::test::Locket;
    use locket::declaration::Hosts;
    use locket::{Error, Principal, log};

    use super::*;

    /// The declaration a test's `deploy` holds, shared with its `log`.
    type Held = Arc<Mutex<Option<Declaration>>>;

    /// Returns what `held` holds.
    fn held(held: &Held) -> Option<Declaration> {
        held.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Returns the newest event of `topic` in a log that holds `published` at offset 1 alone.
    fn newest(topic: &str, published: &Held) -> Option<log::Record> {
        let declaration = held(published).filter(|_| topic == Declaration::TOPIC)?;
        Some(log::Record {
            offset: 1,
            time: 0,
            author: Principal::Operator,
            key: locket::encode(&()),
            value: Some(locket::encode(&declaration)),
            blobs: Vec::new(),
        })
    }

    // A deploy shows each host and component new against an empty topic, publishes, and
    // follows the host until it runs its component on the published declaration.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_deploy_publishes_and_follows_each_host() {
        let evaluated: Held = Arc::default();
        let published: Held = Arc::default();
        let deploying = {
            let (evaluated, published) = (evaluated.clone(), published.clone());
            move |_: Principal, request: Vec<u8>| {
                let (evaluated, published) = (evaluated.clone(), published.clone());
                async move {
                    let response = match locket::decode::<deploy::Request>(&request)? {
                        deploy::Request::Evaluate => deploy::Response::Evaluated {
                            declaration: Box::new(held(&evaluated).expect("a declaration")),
                            machines: BTreeMap::new(),
                            requirements: BTreeMap::new(),
                        },
                        deploy::Request::Publish(declaration) => {
                            *published.lock().unwrap_or_else(PoisonError::into_inner) =
                                Some(*declaration);
                            deploy::Response::Published(1)
                        }
                        deploy::Request::Resources { .. } => {
                            return Err(Error::Reject("unexpected request".into()));
                        }
                    };
                    Ok(locket::encode(&response))
                }
            }
        };
        let logging = {
            let published = published.clone();
            move |_: Principal, request: Vec<u8>| {
                let published = published.clone();
                async move {
                    let response = match locket::decode::<log::Request>(&request)? {
                        log::Request::Get { topic, .. } => {
                            log::Response::Record(newest(&topic, &published))
                        }
                        log::Request::Range { topic, after, .. } => {
                            let record = newest(&topic, &published)
                                .filter(|record| after.is_none_or(|after| record.offset > after));
                            if record.is_none() {
                                tokio::time::sleep(Duration::from_secs(1)).await;
                            }
                            log::Response::Records(record.into_iter().collect())
                        }
                        _ => return Err(Error::Reject("unexpected request".into())),
                    };
                    Ok(locket::encode(&response))
                }
            }
        };
        let locket = Locket::builder()
            .seed(1)
            .host("one")
            .native(DEPLOY, Hosts::Operator, "locket:deploy@1", deploying)
            .native("log", Hosts::Named(vec!["one".into()]), "locket:log@1", logging)
            .build()
            .await;
        locket.running().await;
        *evaluated.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(locket.declaration().clone());

        let options = Options {
            diff: false,
            yes: true,
        };
        let mut out = Vec::new();
        let refuse = || -> Result<bool> { bail!("asked to confirm") };
        deploy(locket.operator(), "test", &Own::default(), &options, refuse, &mut out)
            .await
            .expect("a deploy");

        let out = String::from_utf8(out).expect("text");
        let out = anstream::adapter::strip_str(&out).to_string();
        assert!(
            out.starts_with(
                "+ host one: x86_64-linux\n\
                 + component deploy: on the operator\n\
                 + component log: on one\n\
                 published the declaration at offset 1\n"
            ),
            "{out}"
        );
        assert!(out.ends_with("✓ one: runs 1 component\n"), "{out}");
        assert_eq!(held(&published).as_ref(), Some(locket.declaration()));
    }
}
