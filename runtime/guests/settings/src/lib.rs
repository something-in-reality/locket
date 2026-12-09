//! Exports `wasi:cli/run`: writes the setting `locket-id`, read through `wasi:config/store`, to
//! `/data/locket-id`.

use exports::wasi::cli::run::Guest;
use wasi::config::store;

wit_bindgen::generate!({ path: ".", world: "local:settings/settings", generate_all });

struct Settings;

export!(Settings);

impl Guest for Settings {
    async fn run() -> Result<(), ()> {
        let id = store::get("locket-id").map_err(drop)?.ok_or(())?;
        std::fs::write("/data/locket-id", id).map_err(drop)
    }
}
