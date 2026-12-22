//! The public addresses of the edges, which the locket's hostnames point at.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::Duration;

use locket::schema::database::Position;
use locket::schema::edge::local;
use locket::schema::kernel::Status;
use locket::schema::{Error, Name, Result};
use locket::{Topic, sleep};

/// The wait before the statuses are followed again after the database refused.
const AGAIN: Duration = Duration::from_secs(10);

/// The edges and the addresses that were last read of each, from the statuses of their kernels.
#[derive(Debug, Default)]
pub(crate) struct Edges(RefCell<BTreeMap<Name, BTreeSet<IpAddr>>>);

impl Edges {
    /// Returns the public addresses of `edges`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while an edge has published none.
    pub(crate) async fn addresses(&self, edges: &[Name]) -> Result<BTreeSet<IpAddr>> {
        let statuses = Topic::<Status>::new();
        let mut read = BTreeMap::new();
        for edge in edges {
            let status = statuses.get(edge).await?.and_then(|status| status.value);
            read.insert(
                edge.clone(),
                status.as_ref().map(public).unwrap_or_default(),
            );
        }
        let unknown = read.iter().find(|(_, addresses)| addresses.is_empty());
        let unknown = unknown.map(|(edge, _)| edge.clone());
        let addresses = read.values().flatten().copied().collect();
        self.0.replace(read);
        match unknown {
            Some(edge) => Err(Error::Retry(format!("`{edge}` has no public address yet"))),
            None => Ok(addresses),
        }
    }

    /// Waits until an edge has other addresses than were last read, and returns the place of the
    /// status that says so.
    pub(crate) async fn changed(&self) -> Position {
        loop {
            match self.follow().await {
                Ok(changed) => return changed,
                Err(error) => eprintln!("failed to follow the edges' addresses: {error}"),
            }
            sleep(AGAIN).await;
        }
    }

    async fn follow(&self) -> Result<Position> {
        let mut statuses = Topic::<Status>::new().follow().await?;
        loop {
            let moved = self.0.borrow().iter().find_map(|(edge, known)| {
                let status = statuses.table().get(edge.as_str())?;
                let moved = public(status.value.as_ref()?) != *known;
                moved.then_some(status.position)
            });
            if let Some(moved) = moved {
                return Ok(moved);
            }
            statuses.changed().await?;
        }
    }
}

/// Returns the addresses of `status` that are public.
fn public(status: &Status) -> BTreeSet<IpAddr> {
    let addresses = status.addresses.iter().copied();
    addresses.filter(|&address| !local(address)).collect()
}
