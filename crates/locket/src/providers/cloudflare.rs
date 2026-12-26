//! The records of the apps and the modules, and the proxy before the public hosts.

use anyhow::{Context, Result, ensure};
use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

use super::{Account, Send, contains, line};

const ZONES: &str = "https://api.cloudflare.com/client/v4/zones";

/// What differs from the defaults of a zone: Cloudflare checks the certificates of the hosts and inserts no script into a
/// page, and its cache and that of a browser keep what an app allows with `Cache-Control`.
const SETTINGS: &str = r#"{
    "settings/ssl": { "value": "strict" },
    "settings/min_tls_version": { "value": "1.2" },
    "settings/browser_cache_ttl": { "value": 0 },
    "settings/email_obfuscation": { "value": "off" },
    "rulesets/phases/http_config_settings/entrypoint": { "rules": [{ "expression": "true",
        "action": "set_config", "action_parameters": { "disable_rum": true } }] },
    "rulesets/phases/http_request_cache_settings/entrypoint": { "rules": [{ "expression": "true",
        "action": "set_cache_settings",
        "action_parameters": { "cache": true, "edge_ttl": { "mode": "bypass_by_default" } } }] }
}"#;

/// The zones at Cloudflare that belong to the locket, as `flake.nix` declares them.
#[derive(Deserialize)]
pub(crate) struct Cloudflare {
    pub(crate) zones: Vec<String>,
}

impl Cloudflare {
    // r[provider.names]
    /// Makes the records and the settings of the zones the desired ones.
    pub(crate) async fn apply(
        &self,
        account: &Account<'_, impl Send>,
        records: &[Value],
    ) -> Result<()> {
        let is_in = |zone: &str, record: &Value| {
            let name = record["name"].as_str().and_then(|name| name.strip_suffix(zone));
            name.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        };
        for record in records {
            let (name, is_known) = (&record["name"], self.zones.iter().any(|it| is_in(it, record)));
            ensure!(is_known, "{name} is in none of the zones: add its zone to `cloudflare.zones`");
        }
        for zone in &self.zones {
            let found = account.get(&format!("{ZONES}?name={zone}")).await?;
            let id = found[0]["id"].as_str().with_context(|| {
                format!("the token in `cloudflare.secret` does not reach the zone `{zone}`")
            })?;
            let url = format!("{ZONES}/{id}/dns_records");
            let present = account.get(&format!("{url}?per_page=5000")).await?;
            let present = present.as_array().with_context(|| format!("`{zone}` has no records"))?;
            let desired: Vec<_> = records.iter().filter(|it| is_in(zone, it)).collect();
            // A name can't have two records that exclude each other, so the old ones go first.
            for old in present.iter().filter(|now| !desired.iter().any(|it| contains(now, it))) {
                let url = format!("{url}/{}", old["id"].as_str().unwrap_or_default());
                account
                    .change(format!("- {}", line(old)), Method::DELETE, &url, &Value::Null)
                    .await?;
            }
            for new in desired.iter().filter(|it| !present.iter().any(|now| contains(now, it))) {
                account.change(format!("+ {}", line(new)), Method::POST, &url, new).await?;
            }
            for (path, body) in serde_json::from_str::<serde_json::Map<_, _>>(SETTINGS)? {
                let method = if body["rules"].is_null() { Method::PATCH } else { Method::PUT };
                let name = format!("{zone}: {path} {body}");
                account.set(&name, method, &format!("{ZONES}/{id}/{path}"), &body).await?;
            }
        }
        Ok(())
    }
}
