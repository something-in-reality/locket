//! What the log holds, as a person reads it: `status`, what each host runs; `logs`, the lines its
//! components wrote to standard error; and `ssh`, a shell on a host.

use std::io::Write;

use anyhow::{Context as _, Result};
use locket::Event as _;
use locket::kernel::Diagnostic;
use log::Offset;

use crate::follow::{self, Observed};
use crate::send::topic;
use crate::{Command, Exit, Refusal, deploy, render};

/// The most events one read of `locket:diagnostic@1` takes.
const PAGE: usize = 256;

impl Command {
    /// Writes to `out` what each host of the declaration published runs, beside its switch.
    /// Exits converged where each runs it, failed where one failed, and unfinished otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Undeclared`] where no declaration is published,
    /// [`Refusal::Unreachable`] where the log does not answer, and the errors of the files, the
    /// kernel and `out`.
    pub async fn status(self, out: &mut (dyn Write + Send)) -> Result<Exit> {
        let deploy::Published {
            started,
            declaration,
            ..
        } = deploy::published(self).await?;
        let observed: Observed = follow::observe(&started.log, &declaration)
            .await
            .map_err(Refusal::Unreachable)?;
        for line in render::status(&declaration, &observed.statuses, &observed.switches) {
            writeln!(out, "{line}")?;
        }
        let progress = follow::progress(&declaration, &observed);
        Ok(follow::verdict(&progress).unwrap_or(Exit::Unfinished))
    }

    /// Writes to `out` each line the log holds that a component wrote to standard error: those
    /// of `host`, and of `component`, where given.
    ///
    /// # Errors
    ///
    /// As [`Command::status`].
    pub async fn logs(
        self,
        host: Option<&str>,
        component: Option<&str>,
        out: &mut (dyn Write + Send),
    ) -> Result<Exit> {
        let deploy::Published { started, .. } = deploy::published(self).await?;
        let diagnostics = topic(Diagnostic::TOPIC);
        let mut from = Offset::from(0);
        loop {
            let events = started
                .log
                .range(locket::native::LOCKET, &diagnostics, from, PAGE)
                .await;
            let events = events.map_err(Refusal::Unreachable)?;
            let Some(last) = events.last() else {
                return Ok(Exit::Converged);
            };
            from = last.offset.next();
            for event in &events {
                let Some(diagnostic) = event
                    .value
                    .as_deref()
                    .and_then(|value| locket::decode::<Diagnostic>(value).ok())
                else {
                    continue;
                };
                let shown = host.is_none_or(|host| diagnostic.host == host)
                    && component.is_none_or(|component| diagnostic.component == component);
                if shown {
                    writeln!(out, "{}", render::diagnostic(&diagnostic))?;
                }
            }
        }
    }

    /// Opens a shell, or runs `argv`, on the host `host` as `user`, and returns its exit code.
    ///
    /// # Errors
    ///
    /// Returns the errors of the files, the kernel and the session.
    pub async fn ssh(self, host: &str, user: &str, argv: &[String]) -> Result<u8> {
        let deploy::Published {
            locket, started, ..
        } = deploy::published(self).await?;
        let name: identity::Name = host
            .parse()
            .with_context(|| format!("invalid host `{host}`"))?;
        let keys = ssh::Keys::from(&locket.child(&name));
        let stream = ssh::open(&started.kernel, host).await?;
        let session = ssh::Session::connect(stream, &keys, user).await?;
        let exit = session.attach(argv).await?;
        session.close().await?;
        Ok(exit.code())
    }
}
