//! The public addresses of the edge, which the locket's hostnames point at.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::time::Duration;

use locket::schema::database::Position;
use locket::schema::edge::local;
use locket::schema::kernel::Status;
use locket::schema::{Error, Name, Result};
use locket::{Topic, sleep};

/// The wait before the statuses are followed again after the database refused.
const AGAIN: Duration = Duration::from_secs(10);

/// The edge and the addresses that were last read of it, from the status of its kernel.
#[derive(Debug, Default)]
pub(crate) struct Edge(RefCell<Option<(Name, BTreeSet<IpAddr>)>>);

impl Edge {
    /// Returns the public addresses of `edge`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] while it has published none.
    pub(crate) async fn addresses(&self, edge: &Name) -> Result<BTreeSet<IpAddr>> {
        let status = Topic::<Status>::new().get(edge).await?;
        let status = status.and_then(|status| status.value);
        let addresses = status.as_ref().map(public).unwrap_or_default();
        self.0.replace(Some((edge.clone(), addresses.clone())));
        if addresses.is_empty() {
            return Err(Error::Retry(format!("`{edge}` has no public address yet")));
        }
        Ok(addresses)
    }

    /// Waits until the edge has other addresses than were last read, and returns the place of the
    /// status that says so.
    pub(crate) async fn changed(&self) -> Position {
        loop {
            match self.follow().await {
                Ok(changed) => return changed,
                Err(error) => eprintln!("failed to follow the edge's addresses: {error}"),
            }
            sleep(AGAIN).await;
        }
    }

    async fn follow(&self) -> Result<Position> {
        let mut statuses = Topic::<Status>::new().follow().await?;
        loop {
            let moved = self.0.borrow().as_ref().and_then(|(edge, known)| {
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
