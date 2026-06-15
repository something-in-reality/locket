//! reconciler status — observe the fleet. The operator dials one member's
//! control plane and asks it to fold the whole fleet; that member's guest
//! does the fan-out over the mesh. Native code here makes one dial and
//! prints — the aggregation lives guest-side, and each row is still the
//! probing host's own self-report.

use anyhow::{Context, Result};
use identity::Seed;
use mesh::StatusReport;
use world::model::World;

/// The world as dialing material: every host with a minted identity,
/// addressed through the cluster relay.
fn roster_of(world: &World) -> Result<mesh::Roster> {
    mesh::Roster::parse(
        world
            .hosts
            .iter()
            .filter_map(|(name, host)| host.endpoint.as_deref().map(|id| (name.as_str(), id))),
        world.relay_url.as_deref(),
    )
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

/// Asks members in turn to fold the fleet; the first that answers wins. An
/// empty result means none did.
async fn fold(endpoint: &mesh::Endpoint, roster: &mesh::Roster) -> Vec<StatusReport> {
    for peer in &roster.peers {
        if let Some(addr) = roster.addr_of(&peer.name)
            && let Ok(reports) = mesh::fleet(endpoint, addr).await
        {
            return reports;
        }
    }
    Vec::new()
}

/// Each declared host's row: its self-report from the folded matrix, or its
/// declared state when it is fresh, unkeyed, or unreachable from the folder.
fn print(world: &World, reports: &[StatusReport]) {
    let width = world.hosts.keys().map(String::len).max().unwrap_or(0);
    for (name, host) in &world.hosts {
        if host.system.is_none() {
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
            None => println!("{name:width$}  unreachable"),
        }
    }
    if reports.is_empty() {
        println!("\n(no member answered — the fleet could not be folded)");
    }
}
