//! [`Provisioner`]: the provisioner's passes, each a function of the newest `Declaration`, and
//! [`connect`], the tunnel's connector, `cloudflared`, run as a child of the process.
//!
//! A pass runs unless `protocol::provisioned` holds and the process holds the tunnel's
//! credentials: it installs the declaration, opens its provider declarations, reconciles them with
//! the tunnel named for the cluster, which routes the domain of each of the topology's apps to
//! this host's HTTP listener, and appends a `Provision` unless it equals the newest. A failed pass
//! runs again after a backoff.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use identity::{Credential, Name};
use lock::placement::SealedCopy;
use log::{Log, Writer};
use nix::Daemon;
use protocol::{Declaration, Newest, Provision};
use provision::{Credentials, Mode, Tunnel};
use secrecy::{ExposeSecret as _, SecretSlice, SecretString};
use tokio::process::Command;
use tokio::sync::watch;
use tracing::{info, warn};

use super::install::Installer;
use super::pass::Backoff;

/// The provider whose token reconciles the declaration.
const CLOUDFLARE: &str = "cloudflare";

/// This host's HTTP listener, the service the tunnel routes each domain to.
const SERVICE: &str = "http://127.0.0.1:80";

/// The longest a reconciliation takes.
const RECONCILE: Duration = Duration::from_mins(10);

/// The wait before the connector restarts after it exits.
const RESTART: Duration = Duration::from_secs(5);

/// The provisioner: the cluster it provisions, the provider's token and the tunnel's secret,
/// opened from the host input, the log and its writer of `Provision`, which opens at the first
/// append once a `Declaration` names the provisioner, and the token `cloudflared` runs the tunnel
/// with, once a pass returns its credentials.
#[derive(Debug)]
pub(crate) struct Provisioner {
    cluster: Name,
    token: SecretString,
    secret: SecretSlice<u8>,
    log: Log,
    writer: Option<Writer<Provision>>,
    tunnel: watch::Sender<Option<SecretString>>,
}

impl Provisioner {
    /// Returns the provisioner of `inputs`, opened with `credential`'s seed, appending to `log`,
    /// and the tunnel token its passes send to [`connect`].
    ///
    /// # Errors
    ///
    /// The Cloudflare token missing, and a sealed input failing to open.
    pub(crate) fn new(
        inputs: &lock::role::Provisioner,
        credential: &Credential,
        log: Log,
    ) -> Result<(Provisioner, watch::Receiver<Option<SecretString>>)> {
        let open = |copy: &SealedCopy| {
            let parts = copy.associated_data.each_ref().map(String::as_bytes);
            credential.seed().open(&parts, &copy.sealed)
        };
        let token = inputs
            .tokens
            .get(&CLOUDFLARE.parse::<Name>()?)
            .context("expected the provisioner's input to hold a token for `cloudflare`")?;
        let token = String::from_utf8(open(token)?.to_vec())
            .context("expected the Cloudflare token to be UTF-8")?;
        let secret = open(&inputs.tunnel).context("opening the tunnel's secret")?;
        let (tunnel, receiver) = watch::channel(None);
        let provisioner = Provisioner {
            cluster: credential.names().cluster.clone(),
            token: SecretString::from(token),
            secret: SecretSlice::from(secret.to_vec()),
            log,
            writer: None,
            tunnel,
        };
        Ok((provisioner, receiver))
    }

    /// Runs a pass on each change of the newest `Declaration` or `Provision`, installing the
    /// declaration with `installer`.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        mut self,
        installer: Installer,
        mut declarations: watch::Receiver<Newest<Declaration>>,
        mut provisions: watch::Receiver<Newest<Provision>>,
    ) -> Result<Infallible> {
        let mut backoff = Backoff::default();
        loop {
            let passed = self.pass(&installer, &declarations, &provisions).await;
            let changed = async {
                tokio::select! {
                    changed = declarations.changed() => changed,
                    changed = provisions.changed() => changed,
                }
                .context("a fold ended")
            };
            backoff.next("provisioner", passed, changed).await?;
        }
    }

    /// Reconciles the newest declaration, unless it is provisioned and the connector holds the
    /// tunnel's credentials, and appends its `Provision` unless it equals the newest.
    async fn pass(
        &mut self,
        installer: &Installer,
        declarations: &watch::Receiver<Newest<Declaration>>,
        provisions: &watch::Receiver<Newest<Provision>>,
    ) -> Result<()> {
        let (declaration, newest) = {
            let (declarations, provisions) = (declarations.borrow(), provisions.borrow());
            let current =
                protocol::provisioned(&declarations, &provisions) && self.tunnel.borrow().is_some();
            let Some(declaration) = declarations.get().filter(|_| !current).cloned() else {
                return Ok(());
            };
            let newest = provisions.get().map(|provision| provision.payload.clone());
            (declaration, newest)
        };
        let providers = installer.providers(&declarations.borrow(), Some(declaration.author));
        let mut daemon = Daemon::connect().await?;
        let source = &declaration.payload.source;
        installer
            .install(source, declaration.payload.closure, providers, &mut daemon)
            .await?;
        let reconciled = self.reconcile(&declaration.payload).await;
        let provision = Provision {
            declaration: declaration.offset,
            result: reconciled
                .as_ref()
                .map(|_| ())
                .map_err(|error| format!("{error:#}")),
        };
        if newest.as_ref() != Some(&provision) {
            let writer = match self.writer.take() {
                Some(writer) => writer,
                None => self.log.writer().await?,
            };
            let offset = self.writer.insert(writer).append(&provision).await?;
            info!(%offset, result = ?provision.result, "provisioned");
        }
        let token = token(&reconciled?)?;
        self.tunnel.send_if_modified(|held| {
            let modified = held
                .as_ref()
                .is_none_or(|held| held.expose_secret() != token.expose_secret());
            if modified {
                *held = Some(token);
            }
            modified
        });
        Ok(())
    }

    /// Reconciles the provider accounts `declaration` declares and the cluster's tunnel, and
    /// returns the tunnel's credentials.
    async fn reconcile(&self, declaration: &Declaration) -> Result<Credentials> {
        let providers = PathBuf::from(&declaration.source)
            .join(lock::CLUSTERS)
            .join(self.cluster.as_str())
            .join("providers");
        let hostnames: BTreeSet<String> = declaration
            .topology
            .apps()
            .values()
            .filter_map(|app| app.domain.clone())
            .collect();
        let tunnel = Tunnel {
            name: self.cluster.to_string(),
            secret: self.secret.clone(),
            service: SERVICE.to_owned(),
            hostnames,
        };
        let providers = provision::Declaration::open(providers)?;
        let reconciled = providers.reconcile(&self.token, &tunnel, Mode::Apply);
        let report = tokio::time::timeout(RECONCILE, reconciled)
            .await
            .context("the reconciliation outlasted its bound")??;
        report
            .credentials
            .context("expected an applied pass to hold the tunnel's credentials")
    }
}

/// Returns the token `cloudflared` runs the tunnel of `credentials` with: the standard base64 of
/// a JSON object of the account's id `a`, the tunnel's id `t` and its secret in base64 `s`.
fn token(credentials: &Credentials) -> Result<SecretString> {
    let json = serde_json::json!({
        "a": credentials.account_tag,
        "t": credentials.tunnel_id,
        "s": BASE64_STANDARD.encode(credentials.tunnel_secret.expose_secret()),
    });
    Ok(SecretString::from(
        BASE64_STANDARD.encode(serde_json::to_vec(&json)?),
    ))
}

/// Runs `cloudflared` with the tunnel token `tunnel` holds, from the first one a pass sends:
/// restarted after it exits, and when the token changes.
///
/// # Errors
///
/// The provisioner ending.
pub(crate) async fn connect(
    mut tunnel: watch::Receiver<Option<SecretString>>,
) -> Result<Infallible> {
    loop {
        let token = tunnel.borrow_and_update().clone();
        let Some(token) = token else {
            tunnel.changed().await.context("the provisioner ended")?;
            continue;
        };
        let child = Command::new("cloudflared")
            .args(["tunnel", "--no-autoupdate", "run"])
            .env("TUNNEL_TOKEN", token.expose_secret())
            .kill_on_drop(true)
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                warn!(%error, "starting cloudflared");
                tokio::time::sleep(RESTART).await;
                continue;
            }
        };
        info!("cloudflared runs the tunnel");
        tokio::select! {
            exited = child.wait() => {
                warn!(?exited, "cloudflared exited");
                tokio::time::sleep(RESTART).await;
            }
            changed = tunnel.changed() => {
                changed.context("the provisioner ended")?;
                info!("restarting cloudflared with the tunnel's new credentials");
            }
        }
    }
}
