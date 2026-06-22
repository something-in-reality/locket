//! reconciler status — observe the fleet. The operator dials one member's
//! control plane and asks it to fold the whole fleet; that member's guest
//! does the fan-out over the mesh. Native code here makes one dial and
//! prints — the aggregation lives guest-side, and each row is still the
//! probing host's own self-report.

use std::time::Duration;

use anyhow::{Context, Result};
use identity::Seed;
use mesh::StatusReport;
use world::model::World;

/// The world as dialing material: every *member* (a deployed host running
/// hostd) with a minted identity, addressed through the cluster relay. A fresh
/// host has a minted identity but no daemon to answer, so dialing it only
/// spends the dial timeout for nothing; only members are left in the roster.
fn roster_of(world: &World) -> Result<mesh::Roster> {
    let members = world
        .hosts
        .iter()
        .filter_map(|(name, host)| match host.endpoint.as_deref() {
            Some(id) if !host.is_fresh() => Some((name.as_str(), id)),
            _ => None,
        });
    mesh::Roster::parse(members, world.relay_url.as_deref())
}

pub async fn run(seed: &Seed, world: &World) -> Result<()> {
    let secret = identity::iroh_key(&identity::operator_root(seed)?)?;
    let roster = roster_of(world)?;
    let endpoint = mesh::endpoint(secret, roster.relay.as_ref())
        .await
        .context("joining the mesh")?;

    let reports = fold(&endpoint, &roster).await;
    print(world, &reports);

    endpoint.close().await;
    Ok(())
}

/// A folded response should arrive well within this, even when the folding
/// member dials the whole fleet on the operator's behalf.
const FOLD_TIMEOUT: Duration = Duration::from_secs(20);

/// Asks members in turn to fold the fleet; the first that answers wins. Each
/// attempt is bounded, so an unresponsive member cannot hang the tool. A
/// failure is reported, not swallowed: without the reason the operator cannot
/// tell a down member from an unreachable relay or a decode mismatch. An empty
/// result means no member answered.
async fn fold(endpoint: &mesh::Endpoint, roster: &mesh::Roster) -> Vec<StatusReport> {
    for peer in &roster.peers {
        let addr = roster.addr_for(peer);
        match tokio::time::timeout(FOLD_TIMEOUT, mesh::fleet(endpoint, addr)).await {
            Ok(Ok(reports)) => return reports,
            Ok(Err(e)) => eprintln!("status: {} could not fold the fleet: {e:#}", peer.name),
            Err(_) => eprintln!("status: {} timed out folding the fleet", peer.name),
        }
    }
    Vec::new()
}

/// Each declared host's row: its self-report from the folded matrix, or its
/// declared state when it is fresh, unkeyed, or absent from the fold. The
/// matrix is one member's view, so "unreachable from the folder" means that
/// member could not reach the host — another member might; the row reflects
/// the fold, not an absolute verdict.
fn print(world: &World, reports: &[StatusReport]) {
    let width = world.hosts.keys().map(String::len).max().unwrap_or(0);
    for (name, host) in &world.hosts {
        if host.is_fresh() {
            println!("{name:width$}  fresh — declared, never deployed");
            continue;
        }
        if host.endpoint.is_none() {
            println!("{name:width$}  member without identity — run reconcile");
            continue;
        }
        match reports.iter().find(|r| &r.host == name) {
            Some(report) => {
                let generation = report
                    .generation
                    .rsplit('/')
                    .next()
                    .unwrap_or(&report.generation);
                let peers = report
                    .peers
                    .iter()
                    .map(|p| format!("{} {}", p.name, if p.reachable { "✓" } else { "✗" }))
                    .collect::<Vec<_>>()
                    .join("  ");
                println!("{name:width$}  {generation}  {peers}");
            }
            None => println!("{name:width$}  unreachable from the folder"),
        }
    }
    if reports.is_empty() {
        println!("\n(no member answered — the fleet could not be folded)");
    }
}
