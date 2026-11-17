//! Plans a `providers` directory against the live Cloudflare API under `Mode::Plan`, which reads
//! and changes nothing, and prints the plan.
//!
//! ```sh
//! CLOUDFLARE_API_TOKEN=… cargo run -p provision --example plan -- \
//!     <providers> <tunnel> <service> [<hostname>…]
//! ```
//!
//! The tunnel's secret is 32 zero bytes, so a held tunnel of that name plans a secret update.

use anyhow::Context as _;
use provision::{Declaration, Mode, Tunnel};
use secrecy::{SecretSlice, SecretString};

const USAGE: &str = "usage: plan <providers> <tunnel> <service> [<hostname>...]";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut arguments = std::env::args().skip(1);
    let providers = arguments.next().context(USAGE)?;
    let name = arguments.next().context(USAGE)?;
    let service = arguments.next().context(USAGE)?;
    let tunnel = Tunnel {
        name,
        secret: SecretSlice::from(vec![0; 32]),
        service,
        hostnames: arguments.collect(),
    };
    let token = SecretString::from(
        std::env::var("CLOUDFLARE_API_TOKEN").context("CLOUDFLARE_API_TOKEN is unset")?,
    );

    let report = Declaration::open(providers)?
        .reconcile(&token, &tunnel, Mode::Plan)
        .await?;
    print!("{report}");
    match report.credentials {
        Some(credentials) => println!("tunnel {} is held", credentials.tunnel_id),
        None => println!("tunnel {} is absent", tunnel.name),
    }
    Ok(())
}
