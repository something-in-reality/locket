//! `locket status`: what each host's kernel answers it runs, beside the host's newest switch.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use futures::future::join_all;
use locket::declaration::Declaration;
use locket::nix::Switch;
use locket::{Client as _, Record};

use crate::operator::{self, ASK, Operator, Shipped};
use crate::{key, render};

/// Shows what each host of the locket in `directory` runs.
///
/// The operator's kernel routes by the hosts `locket.toml` states until it reads the newest
/// declaration from `log`, and then by that declaration's; it runs no component.
///
/// # Errors
///
/// Returns an error where `locket.toml`, the key or a shipped component does not read.
pub(crate) async fn run(directory: &Path) -> Result<()> {
    let manifest = operator::manifest(directory)?;
    let root = key::read()?;
    let locket = root.child(&manifest.name);
    let routing = operator::routing(&manifest, &locket, &Shipped::new()?)?;
    let started = operator::start(locket, None, Vec::new()).await?;
    let kernel = &started.kernel;
    kernel.declare(routing.clone());
    let newest = tokio::time::timeout(ASK, kernel.get::<Declaration>(&())).await;
    let declaration = match newest {
        Ok(Ok(Some(Record {
            value: Some(declaration),
            ..
        }))) => declaration,
        _ => routing,
    };
    kernel.declare(operator::hosted(&declaration));
    let lines = render::status(
        &declaration,
        &statuses(kernel, &declaration).await,
        &switches(kernel, &declaration).await,
    );
    for line in lines {
        anstream::println!("{line}");
    }
    Ok(())
}

/// Returns what each host of `declaration` answers it runs.
async fn statuses<O: Operator>(
    operator: &O,
    declaration: &Declaration,
) -> BTreeMap<String, Option<locket::kernel::Status>> {
    let asked = declaration
        .hosts
        .keys()
        .map(|host| async move { (host.clone(), operator::status(operator, host).await) });
    join_all(asked).await.into_iter().collect()
}

/// Returns the newest switch of each host of `declaration` that `log` holds one of.
async fn switches<O: Operator>(operator: &O, declaration: &Declaration) -> BTreeMap<String, Switch> {
    let asked = declaration.hosts.keys().map(|host| async move {
        let switch = tokio::time::timeout(ASK, operator.get::<Switch>(host)).await;
        match switch {
            Ok(Ok(Some(Record {
                value: Some(switch),
                ..
            }))) => Some((host.clone(), switch)),
            _ => None,
        }
    });
    join_all(asked).await.into_iter().flatten().collect()
}
