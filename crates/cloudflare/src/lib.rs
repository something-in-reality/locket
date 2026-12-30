//! The provider of zones at [Cloudflare](https://developers.cloudflare.com/api/): their settings,
//! DNS records and rules.

use std::{collections::BTreeMap, net::Ipv6Addr};

use locket_provider::{Kind, Resource, Stop, Vendor, with_defaults};
use serde::Deserialize;
use serde_json::{Map, Value, json};

locket_provider::component!(crate::provide, api);

/// The declared zones, as `cloudflare` in the configuration has them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declared {
    #[serde(default)]
    zones: BTreeMap<String, Zone>,
}

/// The declared state of a zone, with the names and values of the API.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Zone {
    /// The settings of the zone, such as `min_tls_version`.
    #[serde(default)]
    settings: Map<String, Value>,
    /// The fields of `bot_management`, such as `ai_training`.
    #[serde(default)]
    bots: Map<String, Value>,
    /// The DNS records beside those of the apps and modules.
    #[serde(default)]
    records: Vec<Value>,
    /// The rules by phase, such as `http_request_dynamic_redirect`.
    #[serde(default)]
    rules: BTreeMap<String, Vec<Value>>,
}

/// The settings that a zone has by default.
fn settings() -> [(&'static str, Value); 5] {
    [
        ("ssl", "strict".into()),
        ("always_use_https", "off".into()),
        ("automatic_https_rewrites", "on".into()),
        ("min_tls_version", "1.0".into()),
        ("tls_1_3", "on".into()),
    ]
}

/// The rules that a zone has by default. Cloudflare inserts no script into a page, and its cache
/// and that of a browser keep what an app allows with `Cache-Control`.
fn rules() -> [(String, Vec<Value>); 2] {
    let rule = |action, parameters: Value| {
        vec![json!({ "expression": "true", "action": action, "action_parameters": parameters })]
    };
    let config = json!({ "disable_rum": true, "email_obfuscation": false });
    let cache = json!({
        "cache": true,
        "edge_ttl": { "mode": "bypass_by_default" },
        "browser_ttl": { "mode": "respect_origin" },
    });
    [
        ("http_config_settings".to_owned(), rule("set_config", config)),
        ("http_request_cache_settings".to_owned(), rule("set_cache_settings", cache)),
    ]
}

const ZONES: &str = "api/client/v4/zones";

/// The description of the rules of a zone that has had no other record than the declared ones.
const MANAGED: &str = "Locket manages the records of this zone";

/// Makes the zones the declared ones.
///
/// # Errors
///
/// Returns why it can't continue.
pub fn provide(Declared { zones }: &Declared, vendor: &mut Vendor) -> Result<(), Stop> {
    let mut all = Kind { name: "zone", present: BTreeMap::new() };
    for zone in vendor.list(&format!("{ZONES}?per_page=50"), "/result")? {
        let target = format!("{ZONES}/{}", text(&zone, "id"));
        all.present.insert(text(&zone, "name").to_owned(), Resource { target, fields: zone });
    }
    vendor.delete_others(&all, true, |name| zones.contains_key(name))?;
    if let Some(name) = zones.keys().find(|name| !all.present.contains_key(*name)) {
        return Err(Stop::Failed(format!(
            "the token does not reach a zone `{name}`: add the domain at Cloudflare, which prints \
             the nameservers for its registrar"
        )));
    }
    let of_locket = vendor.records()?;
    if let Some(other) = of_locket.iter().find(|record| zone_of(record, zones).is_none()) {
        return Err(Stop::Failed(format!(
            "no zone in `cloudflare.zones` contains the record `{}`",
            normal(other.clone()).0
        )));
    }
    for (name, zone) in zones {
        let of_zone = of_locket.iter().filter(|record| zone_of(record, zones) == Some(name));
        let records = zone.records.iter().chain(of_zone).cloned().map(normal).collect();
        apply(vendor, name, zone, &all.present[name].target, &records)?;
    }
    Ok(())
}

// r[provider.names]
/// Makes the settings, the records and the rules of a zone the declared ones.
fn apply(
    vendor: &mut Vendor,
    name: &str,
    zone: &Zone,
    path: &str,
    declared: &BTreeMap<String, Value>,
) -> Result<(), Stop> {
    let mut rulesets = Kind { name: "rules", present: BTreeMap::new() };
    for ruleset in vendor.list(&format!("{path}/rulesets?per_page=50"), "/result")? {
        if ruleset["kind"] == "zone" {
            let target = format!("{path}/rulesets/{}", text(&ruleset, "id"));
            let fields = vendor.get(&target)?["result"].take();
            let name = format!("{name}/{}", text(&ruleset, "phase"));
            rulesets.present.insert(name, Resource { target, fields });
        }
    }
    let is_managed = rulesets.present.values().any(|it| it.fields["description"] == MANAGED);
    let new = format!("{path}/dns_records");
    let mut records = Kind { name: "record", present: BTreeMap::new() };
    for record in vendor.list(&format!("{new}?per_page=5000"), "/result")? {
        let target = format!("{new}/{}", text(&record, "id"));
        let (old, fields) = normal(record);
        // Another product of Cloudflare, such as Email Routing, manages such a record.
        let is_foreign = fields["meta"]["read_only"] == true;
        let is_kept = !is_managed && !vendor.may_delete(&format!("record/{old}"));
        // r[provider.conflict]
        let conflict = declared.iter().find(|(_, new)| excludes(name, &fields, new));
        if let Some((new, _)) = conflict
            && !declared.contains_key(&old)
            && (is_foreign || is_kept)
        {
            let remedy = if is_foreign {
                "another product of Cloudflare manages it".to_owned()
            } else {
                format!("declare it, or run `locket deploy --delete 'record/{old}'`")
            };
            return Err(Stop::Failed(format!(
                "`record/{old}` is not declared and excludes `record/{new}`: {remedy}"
            )));
        }
        if !is_foreign {
            records.present.insert(old, Resource { target, fields });
        }
    }

    let id = format!("zone/{name}");
    for (setting, value) in with_defaults(settings(), &zone.settings) {
        let target = format!("{path}/settings/{setting}");
        let present = json!({ &setting: vendor.get(&target)?["result"]["value"] });
        vendor.update(&id, &present, &json!({ setting: &value }), |_| {
            ("PATCH", target, json!({ "value": value }))
        })?;
    }
    let (target, bots) = (format!("{path}/bot_management"), Value::from(zone.bots.clone()));
    let present = vendor.get(&target)?["result"].take();
    vendor.update(&id, &present, &bots, |_| ("PUT", target, bots.clone()))?;

    // The old records go first, since a new one can exclude them.
    let remains = vendor.delete_others(&records, !is_managed, |it| declared.contains_key(it))?;
    for (name, record) in declared {
        vendor.make(&records, name, record, ("POST", &new))?;
    }

    let declared: BTreeMap<_, _> = rules()
        .into_iter()
        .chain(zone.rules.clone())
        .map(|(phase, it)| (format!("{name}/{phase}"), (phase, it)))
        .collect();
    vendor.delete_others(&rulesets, false, |name| declared.contains_key(name))?;
    for (name, (phase, all)) in &declared {
        let description = if remains { "" } else { MANAGED };
        let target = format!("{path}/rulesets/phases/{phase}/entrypoint");
        let ruleset = json!({ "description": description, "rules": all });
        vendor.make(&rulesets, name, &ruleset, ("PUT", &target))?;
    }
    Ok(())
}

/// Returns whether two records of a zone
/// [can't have the same name](https://developers.cloudflare.com/api/resources/dns/subresources/records/methods/create/),
/// and have it. The NS records of the zone itself exclude nothing, and those of a delegated name
/// permit its DS records.
fn excludes(zone: &str, one: &Value, other: &Value) -> bool {
    let name = text(one, "name");
    let [one_type, other_type] = [one, other].map(|record| text(record, "type"));
    let is_exclusive = |ty, other| match ty {
        "CNAME" => ["A", "AAAA", "CNAME"].contains(&other),
        "NS" => name != zone && !["NS", "DS"].contains(&other),
        _ => false,
    };
    name == text(other, "name")
        && (is_exclusive(one_type, other_type) || is_exclusive(other_type, one_type))
}

/// Returns the zone with the longest name that contains the name of a record.
fn zone_of<'a>(record: &Value, zones: &'a BTreeMap<String, Zone>) -> Option<&'a String> {
    let is_in = |zone: &&String| {
        let rest = text(record, "name").strip_suffix(zone.as_str());
        rest.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    zones.keys().filter(is_in).max_by_key(|zone| zone.len())
}

/// Returns a record in the form in which Cloudflare
/// [stores](https://developers.cloudflare.com/dns/manage-dns-records/reference/dns-record-types/)
/// it, after its name, type and content. Its time to live is automatic by default.
fn normal(mut record: Value) -> (String, Value) {
    let content = text(&record, "content");
    let content = match text(&record, "type") {
        "AAAA" => content.parse::<Ipv6Addr>().map_or(content.into(), |it| it.to_string()),
        "CNAME" | "MX" | "NS" => content.trim_end_matches('.').to_lowercase(),
        "TXT" if !content.starts_with('"') => format!("\"{content}\""),
        _ => content.to_owned(),
    };
    let name = format!("{} {} {content}", text(&record, "name"), text(&record, "type"));
    record["content"] = content.into();
    for (field, default) in [("ttl", json!(1)), ("proxied", json!(false))] {
        if record[field].is_null() {
            record[field] = default;
        }
    }
    (name, record)
}

fn text<'a>(resource: &'a Value, field: &str) -> &'a str {
    resource[field].as_str().unwrap_or_default()
}
