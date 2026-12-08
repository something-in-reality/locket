//! `nix`: realises the derivations the declaration states, on the builders it is placed on.
//!
//! It watches `locket:declaration@1` and `locket:run@1`. Each round reads the newest declaration
//! and the newest run of each derivation it states, claims the next derivation of the host's
//! platform (`claim`), realises it through `nix-daemon --stdio` (`build`), and publishes the
//! outcome conditional on its claim, so a claim taken over publishes nothing. It builds one
//! derivation at a time, and once none is left to claim it waits for the next event of either
//! topic. A failure that may pass leaves the claim, which the next round, after a backoff, takes
//! over.
//!
//! Its grant `proc` names `nix-daemon`, which it runs as root.

mod build;
mod claim;

use std::collections::BTreeMap;

use locket::Client;
use locket::declaration::Declaration;
use locket::log::Expected;
use locket::nix::{Run, State};
use nix_store::reconcile::{self, Cursor};

locket::component! {
    "wasi:cli/run" => run,
}

/// Realises the derivations the newest declaration states, for as long as the component runs.
async fn run() -> Result<(), ()> {
    match reconcile::run("nix", async |cursor: &mut Cursor| {
        round(&WORLD, cursor).await
    })
    .await {}
}

/// Claims and realises the next derivation, or waits for the log to change where there is none.
async fn round(client: &impl Client, cursor: &mut Cursor) -> nix_store::Result<()> {
    let host = reconcile::host()?;
    let Some(declaration) = cursor.read(client.get::<Declaration>(&()).await?) else {
        return cursor.changed(client).await;
    };
    let mut runs = BTreeMap::new();
    for derivation in claim::derivations(&declaration) {
        if let Some(record) = client.get::<Run>(&derivation.path).await? {
            cursor.seen(record.offset);
            runs.insert(derivation.path.clone(), record);
        }
    }
    let Some(claim) = claim::next(&declaration, &host, &runs, reconcile::now()) else {
        return cursor.changed(client).await;
    };
    let path = claim.derivation.path.clone();
    let building = Run {
        derivation: path.clone(),
        state: State::Building { host: host.clone() },
    };
    let Ok(claimed) = client.publish_if(&building, claim.expected).await? else {
        return Ok(());
    };
    let mut daemon = nix_store::proc::daemon().await?;
    let state = build::realise(client, &mut daemon, &host, &claim.derivation).await?;
    let outcome = Run {
        derivation: path,
        state,
    };
    if client
        .publish_if(&outcome, Expected::At(claimed))
        .await?
        .is_err()
    {
        eprintln!(
            "nix: outcome of `{}` not published: its claim was taken over",
            outcome.derivation
        );
    }
    Ok(())
}
