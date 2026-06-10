//! `palm status` — observation: dial every member over the mesh and print
//! what the cluster actually looks like. Reads the world; mutates nothing.

use anyhow::{Context, Result};
use palm_core::identity::{self, Seed};
use palm_core::model::World;

/// The world as dialing material: every host with a minted identity,
/// addressed through the cluster relay.
fn roster_of(world: &World) -> Result<mesh::Roster> {
    mesh::Roster::parse(
        world.hosts.iter().filter_map(|(name, host)| {
            host.endpoint
                .as_deref()
                .map(|id| (name.as_str(), id.trim()))
        }),
        world.relay_url.as_deref(),
    )
}

pub async fn run(world: &World) -> Result<()> {
    let seed = Seed::load()?;
    let secret = identity::iroh_face(&identity::operator_root(&seed)?)?;
    let roster = roster_of(world)?;
    let endpoint = mesh::endpoint(secret, roster.relay.as_ref())
        .await
        .context("joining the mesh")?;

    let width = world.hosts.keys().map(String::len).max().unwrap_or(0);
    for (name, host) in &world.hosts {
        if host.system.is_none() {
            println!("{name:width$}  virgin — declared, never deployed");
            continue;
        }
        let Some(addr) = roster.addr_of(name) else {
            println!("{name:width$}  member without identity — run `palm deploy`");
            continue;
        };
        match mesh::status(&endpoint, addr).await {
            Ok(report) => {
                let generation = report
                    .generation
                    .rsplit('/')
                    .next()
                    .unwrap_or(&report.generation)
                    .to_string();
                let peers = report
                    .peers
                    .iter()
                    .map(|p| format!("{} {}", p.name, if p.reachable { "✓" } else { "✗" }))
                    .collect::<Vec<_>>()
                    .join("  ");
                println!("{name:width$}  {generation}  {peers}");
            }
            Err(e) => println!("{name:width$}  unreachable — {e:#}"),
        }
    }

    endpoint.close().await;
    Ok(())
}
