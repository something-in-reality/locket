//! Generates the Cloudflare client with progenitor from the schema at `cloudflare/openapi.json`.

use std::error::Error;
use std::path::Path;

use progenitor::{GenerationSettings, Generator, InterfaceStyle};

/// Writes `$OUT_DIR/cloudflare.rs`: the typed client for `cloudflare/openapi.json`.
fn main() -> Result<(), Box<dyn Error>> {
    let schema = "cloudflare/openapi.json";
    println!("cargo:rerun-if-changed={schema}");

    let spec = serde_json::from_reader(std::fs::File::open(schema)?)?;
    let mut generator =
        Generator::new(GenerationSettings::default().with_interface(InterfaceStyle::Builder));
    let source = prettyplease::unparse(&syn::parse2(generator.generate_tokens(&spec)?)?);

    std::fs::write(
        Path::new(&std::env::var("OUT_DIR")?).join("cloudflare.rs"),
        source,
    )?;
    Ok(())
}
