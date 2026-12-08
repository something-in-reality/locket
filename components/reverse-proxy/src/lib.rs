//! `reverse-proxy`: TLS, certificates and routing by name.
//!
//! It listens on ports 443 and 80 through `wasi:sockets`. On 443 a connection whose ClientHello
//! names a name passed through ([`PASS_THROUGH`]) is spliced, untouched, to its loopback address;
//! any other is terminated with the certificate of its name, and each request is sent through the
//! imported `wasi:http/handler`, which the kernel routes by the request's authority. On its way a
//! browser's session cookie becomes the request's bearer token, and on the way back a `401` to a
//! browser becomes a redirect to the name of `authentication`. Port 80 redirects to `https`.
//!
//! It holds a certificate for every name the declaration states ([`reconcile`]), ordered by ACME
//! from the directory [`DIRECTORY`] with TLS-ALPN-01 answered on 443, and publishes each on
//! [`Certificate`]'s topic, from which every replica serves it. Every private key derives from
//! the setting [`KEY`](locket::setting::KEY) and the name ([`key`]), so it stores nothing.
//!
//! Its settings are [`KEY`](locket::setting::KEY), [`DIRECTORY`] and, where it passes names
//! through, [`PASS_THROUGH`].

mod acme;
mod edge;
mod forward;
mod handler;
mod key;
mod passed;
mod reconcile;
mod tcp;
mod tls;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, anyhow};
use futures::StreamExt as _;
use futures::channel::mpsc;
use locket::certificate::Certificate;
use locket::declaration::Declaration;
use locket::log::Expected;
use locket::{Client as _, Record};
use wasip3::clocks::{monotonic_clock, system_clock};

use crate::acme::Acme;
use crate::edge::Edge;
use crate::key::Key;
use crate::passed::{PASS_THROUGH, passed};
use crate::reconcile::{Held, LEASE, State};
use crate::tls::Certificates;

locket::component! {
    "wasi:cli/run" => run,
}

/// The setting that holds the URL of the ACME directory certificates are ordered from.
pub const DIRECTORY: &str = "directory";

/// How long to wait before sending a request `log` answered with [`locket::Error::Retry`] again.
const RETRY: u64 = 1_000_000_000;

/// Serves until a listener or a watch fails.
async fn run() -> Result<(), ()> {
    serve()
        .await
        .map_err(|error| eprintln!("reverse-proxy stopped: {error:#}"))
}

/// Serves the ports, and holds the certificates.
async fn serve() -> anyhow::Result<()> {
    let key: Key = setting(locket::setting::KEY)?.parse()?;
    let directory = setting(DIRECTORY)?;
    let passed = match locket::config::get(PASS_THROUGH)? {
        Some(value) => {
            passed(&value).with_context(|| format!("invalid setting `{PASS_THROUGH}`"))?
        }
        None => BTreeMap::new(),
    };
    let certificates = Arc::new(Certificates::default());
    let config = tls::config(Arc::clone(&certificates))?;
    let edge = Rc::new(Edge {
        config,
        passed,
        sign_in: RefCell::new(None),
    });
    let (wake, woken) = mpsc::unbounded();
    let controller = Controller {
        key,
        directory,
        certificates,
        edge: Rc::clone(&edge),
        state: RefCell::new(State::default()),
        wake,
    };
    futures::try_join!(
        edge::serve(edge),
        controller.declarations(),
        controller.certificates(),
        controller.reconcile(woken),
    )?;
    Ok(())
}

/// The certificates' controller.
#[derive(Debug)]
struct Controller {
    key: Key,
    directory: String,
    /// What the TLS of port 443 serves.
    certificates: Arc<Certificates>,
    edge: Rc<Edge>,
    state: RefCell<State>,
    /// Wakes [`Controller::reconcile`].
    wake: mpsc::UnboundedSender<()>,
}

impl Controller {
    /// Takes each declaration as it is published: its names, and the name a person signs in at.
    async fn declarations(&self) -> anyhow::Result<()> {
        let newest = retried(async || WORLD.get::<Declaration>(&()).await).await?;
        let mut after = newest.as_ref().map(|record| record.offset);
        if let Some(declaration) = newest.and_then(|record| record.value) {
            self.declare(&declaration);
        }
        loop {
            let records = retried(async || WORLD.watch::<Declaration>(after, 1).await).await?;
            for record in records {
                after = Some(record.offset);
                if let Some(declaration) = record.value {
                    self.declare(&declaration);
                }
            }
        }
    }

    /// Takes `declaration`'s names.
    fn declare(&self, declaration: &Declaration) {
        let names = reconcile::names(declaration, &self.edge.passed);
        self.state.borrow_mut().declare(names);
        *self.edge.sign_in.borrow_mut() = forward::sign_in(declaration);
        let _ = self.wake.unbounded_send(());
    }

    /// Takes each event of the certificates' topic, from its first: serves its certificate and
    /// answers its challenge.
    async fn certificates(&self) -> anyhow::Result<()> {
        let mut after = None;
        loop {
            let records = retried(async || WORLD.watch::<Certificate>(after, 64).await).await?;
            for record in records {
                after = Some(record.offset);
                self.install(&record);
            }
        }
    }

    /// Serves the certificate `record` holds for its name, answers its challenge, and holds it
    /// as the name's state.
    fn install(&self, record: &Record<Certificate>) {
        let name = &record.key;
        let certificate = record.value.as_ref();
        let served = certificate.and_then(|certificate| {
            let chain = certificate.chain.as_deref()?;
            tls::certified(chain, self.key.certificate(name))
                .map_err(|error| eprintln!("certificate of {name} not served: {error:#}"))
                .ok()
        });
        self.certificates.name(name, served);
        let challenge = certificate.and_then(|certificate| {
            let digest = certificate.challenge.as_ref()?;
            tls::challenge(name, digest, self.key.certificate(name))
                .map_err(|error| eprintln!("challenge of {name} not answered: {error:#}"))
                .ok()
        });
        self.certificates.challenge(name, challenge);
        self.state.borrow_mut().hold(name.clone(), Held::of(record));
        let _ = self.wake.unbounded_send(());
    }

    /// Orders each name due a certificate and removes those no name needs, then waits for the
    /// state to change or the next name to fall due.
    async fn reconcile(&self, mut woken: mpsc::UnboundedReceiver<()>) -> anyhow::Result<()> {
        let mut acme = None;
        loop {
            let now = now();
            let plan = self.state.borrow().plan(now);
            for name in &plan.remove {
                retried(async || WORLD.remove::<Certificate>(name).await).await?;
            }
            for name in &plan.order {
                if let Err(error) = self.obtain(name, &mut acme).await {
                    eprintln!("certificate of {name} not obtained: {error:#}");
                }
            }
            let wake = plan.wake.unwrap_or(u64::MAX).min(now + LEASE.as_secs());
            let timer = pin!(monotonic_clock::wait_for(
                wake.saturating_sub(now) * 1_000_000_000
            ));
            futures::future::select(woken.next(), timer).await;
            while woken.try_recv().is_ok() {}
        }
    }

    /// Orders the certificate of `name`, unless another replica is ordering it, and publishes it.
    ///
    /// The order is claimed by publishing the name's newest event again, conditioned on its
    /// offset, and each step after is published conditioned on the one before, so that a replica
    /// whose claim was taken over stops.
    async fn obtain(&self, name: &str, acme: &mut Option<Acme>) -> anyhow::Result<()> {
        let record = retried(async || WORLD.get::<Certificate>(&name.to_owned()).await).await?;
        let held = record.as_ref().and_then(Held::of);
        if held.is_some_and(|held| held.due() > now()) {
            return Ok(());
        }
        let chain = record
            .and_then(|record| record.value)
            .and_then(|certificate| certificate.chain);
        let event = |challenge| Certificate {
            name: name.into(),
            chain: chain.clone(),
            challenge,
        };
        let expected = held.map_or(Expected::Absent, |held| Expected::At(held.offset));
        let Ok(mut offset) = WORLD.publish_if(&event(None), expected).await? else {
            return Ok(());
        };

        let acme = match acme {
            Some(acme) => acme,
            slot @ None => {
                let account = Acme::new(&self.directory, self.key.account(&self.directory));
                slot.insert(account.await?)
            }
        };
        let key = self.key.certificate(name);
        let chain = acme
            .order(name, &key, async |digest| {
                let answer = tls::challenge(name, &digest, key.clone_key())?;
                self.certificates.challenge(name, Some(answer));
                offset = WORLD
                    .publish_if(&event(Some(digest)), Expected::At(offset))
                    .await?
                    .map_err(|_| anyhow!("order of {name} taken over"))?;
                Ok(())
            })
            .await?;
        let issued = Certificate {
            name: name.into(),
            chain: Some(chain),
            challenge: None,
        };
        WORLD
            .publish_if(&issued, Expected::At(offset))
            .await?
            .map_err(|_| anyhow!("order of {name} taken over"))?;
        Ok(())
    }
}

/// Returns the result of `send`, sent again after [`RETRY`] while it is
/// [`Error::Retry`](locket::Error::Retry).
async fn retried<T>(mut send: impl AsyncFnMut() -> locket::Result<T>) -> anyhow::Result<T> {
    loop {
        match send().await {
            Err(locket::Error::Retry(_)) => monotonic_clock::wait_for(RETRY).await,
            result => return Ok(result?),
        }
    }
}

/// Returns the setting `name`.
fn setting(name: &str) -> anyhow::Result<String> {
    locket::config::get(name)?.ok_or_else(|| anyhow!("missing setting `{name}`"))
}

/// Returns the time, in seconds since the Unix epoch.
fn now() -> u64 {
    u64::try_from(system_clock::now().seconds).unwrap_or(0)
}
