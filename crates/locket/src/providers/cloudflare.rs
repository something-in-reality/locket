//! The records of the apps and the modules, and the proxy before the public hosts.

use anyhow::{Context, Result, ensure};
use http::Method;
use locket_runtime::Outside;
use serde_json::{Value, json};

use super::{Account, contains, line};

/// The file of the token.
pub(super) const SECRET: &str = "cloudflare.secret";

const ZONES: &str = "https://api.cloudflare.com/client/v4/zones";

// r[provider.names]
/// Makes the records and the rules of each zone that contains one of `desired` the desired ones.
pub(super) async fn apply(account: &Account<impl Outside>, desired: &[Value]) -> Result<()> {
    let zones = account.get(&format!("{ZONES}?per_page=50")).await?;
    let zones = zones.as_array().context("Cloudflare returns no list of zones")?;
    let is_in = |record: &Value, zone: &Value| {
        let [record, zone] = [record, zone].map(|it| it["name"].as_str().unwrap_or_default());
        record.strip_suffix(zone).is_some_and(|it| it.is_empty() || it.ends_with('.'))
    };
    let other =
        desired.iter().find(|it| !zones.iter().any(|zone| is_in(it, zone))).map_or_default(line);
    ensure!(other.is_empty(), "the token in `{SECRET}` does not reach the zone of `{other}`");
    // Cloudflare checks the certificates of the hosts and inserts no script into a page, and its cache and that of a
    // browser keep what an app allows with `Cache-Control`.
    let rules = json!({
        "http_config_settings": { "expression": "true", "action": "set_config",
            "action_parameters": { "ssl": "strict", "disable_rum": true, "email_obfuscation": false } },
        "http_request_cache_settings": { "expression": "true", "action": "set_cache_settings",
            "action_parameters": { "cache": true, "edge_ttl": { "mode": "bypass_by_default" },
                "browser_ttl": { "mode": "respect_origin" } } },
    });
    for zone in zones.iter().filter(|zone| desired.iter().any(|record| is_in(record, zone))) {
        let desired: Vec<_> = desired.iter().filter(|record| is_in(record, zone)).collect();
        let zone = format!("{ZONES}/{}", zone["id"].as_str().unwrap_or_default());
        let url = format!("{zone}/dns_records");
        let present = account.get(&format!("{url}?per_page=5000")).await?;
        let present = present.as_array().context("Cloudflare returns no list of records")?;
        // A name can't have two records that exclude each other, so the old ones go first.
        for old in present.iter().filter(|now| !desired.iter().any(|it| contains(now, it))) {
            let url = format!("{url}/{}", old["id"].as_str().unwrap_or_default());
            account.change(&format!("- {}", line(old)), Method::DELETE, &url, &Value::Null).await?;
        }
        for new in desired.iter().filter(|it| !present.iter().any(|now| contains(now, it))) {
            account.change(&format!("+ {}", line(new)), Method::POST, &url, new).await?;
        }
        for (phase, rule) in rules.as_object().into_iter().flatten() {
            let url = format!("{zone}/rulesets/phases/{phase}/entrypoint");
            let rules = json!({ "rules": [rule] });
            if !contains(&account.get(&url).await?, &rules) {
                account.change(&format!("~ {phase} {rule}"), Method::PUT, &url, &rules).await?;
            }
        }
    }
    Ok(())
}
