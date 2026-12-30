//! The provider of zones at [Cloudflare](https://developers.cloudflare.com/api/): their settings,
//! DNS records and rules.

use std::{collections::BTreeMap, net::Ipv6Addr};

use locket_provider::{Kind, Resource, Stop, Vendor, contains};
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

const ZONES: &str = "api/client/v4/zones";

/// The content of the TXT record `_locket` of a zone that has had the declared records and rules
/// and no others.
const MANAGED: &str = "Locket deletes the records and rules of this zone that are not declared";

/// The DNS records of a zone by their ids.
type Records = BTreeMap<String, Value>;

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
    let of_locket = of_locket.iter().map(|record| (record, zone_of(record, zones)));
    let of_zones = zones.iter().flat_map(|(name, zone)| {
        let records = zone.records.iter();
        records.map(move |record| (record, Some(name).filter(|zone| is_in(record, zone))))
    });
    let records: Vec<_> = of_locket.chain(of_zones).collect();
    for (record, zone) in &records {
        let problem = if !text(record, "name").is_ascii() {
            "has a name that is not in ASCII: write it as Cloudflare does, with `xn--`"
        } else if zone.is_none() {
            "is not in its zone, or in none that is declared: write its whole name"
        } else {
            continue;
        };
        return Err(Stop::Failed(format!("the record `{}` {problem}", id(record))));
    }
    for (name, zone) in zones {
        let records = records.iter().filter(|(_, zone)| *zone == Some(name));
        let records = records.map(|(record, _)| normal((*record).clone())).collect();
        apply(vendor, name, zone, &all.present[name].target, records)?;
    }
    Ok(())
}

// r[provider.names]
/// Makes the settings, the records and the rules of a zone the declared ones.
fn apply(
    vendor: &mut Vendor,
    zone: &str,
    Zone { settings, bots, rules, .. }: &Zone,
    path: &str,
    mut declared: Records,
) -> Result<(), Stop> {
    let mut rulesets = Kind { name: "rules", present: BTreeMap::new() };
    for ruleset in vendor.list(&format!("{path}/rulesets?per_page=50"), "/result")? {
        if ruleset["kind"] == "zone" {
            let target = format!("{path}/rulesets/{}", text(&ruleset, "id"));
            let fields = vendor.get(&target)?["result"].take();
            let name = format!("{zone}/{}", text(&ruleset, "phase"));
            rulesets.present.insert(name, Resource { target, fields });
        }
    }
    let records = vendor.list(&format!("{path}/dns_records?per_page=5000"), "/result")?;
    let mut present: Records = records.into_iter().map(normal).collect();
    let mark = json!({ "name": format!("_locket.{zone}"), "type": "TXT", "content": MANAGED });
    let (mark, marked) = normal(mark);
    let is_managed = present.remove(&mark).is_some();
    let is_kept = |vendor: &Vendor, id: &str| !is_managed && !vendor.may_delete(id);

    // Each declared record that a present one becomes.
    let mut pairs = Vec::new();
    let mut pair =
        |declared: &mut Records, present: &mut Records, is: fn(&Value, &Value) -> bool| {
            declared.retain(|id, new| {
                let old = present.iter().find(|(_, old)| is(old, new)).map(|(old, _)| old.clone());
                let old = old.and_then(|old| present.remove_entry(&old));
                let is_new = old.is_none();
                pairs.extend(old.map(|old| (old, (id.clone(), new.clone()))));
                is_new
            });
        };
    pair(&mut declared, &mut present, contains);
    pair(&mut declared, &mut present, has_identity);
    // Another product of Cloudflare, such as Email Routing, manages the foreign ones.
    let (foreign, present): (Records, Records) =
        present.into_iter().partition(|(_, record)| record["meta"]["read_only"] == true);
    let (kept, mut present): (Records, Records) =
        present.into_iter().partition(|(id, _)| is_kept(vendor, &format!("record/{id}")));

    refuse_conflicts(zone, &declared, &kept, &foreign)?;
    pair(&mut declared, &mut present, is_same_set);

    let id = format!("zone/{zone}");
    for (setting, value) in settings {
        let target = format!("{path}/settings/{setting}");
        let present = json!({ setting: vendor.get(&target)?["result"]["value"] });
        vendor.update(&id, &present, &json!({ setting: value }), |_| {
            ("PATCH", target, json!({ "value": value }))
        })?;
    }
    if !bots.is_empty() {
        let (target, bots) = (format!("{path}/bot_management"), Value::from(bots.clone()));
        let present = vendor.get(&target)?["result"].take();
        vendor.update(&id, &present, &bots, |_| ("PUT", target, bots.clone()))?;
    }

    // r[provider.atomic]
    let (mut deletes, mut patches, mut posts) = (Vec::new(), Vec::new(), Vec::new());
    for ((old, present), (new, record)) in pairs {
        let mut fields = if has_identity(&present, &record) {
            vendor.compare(&format!("record/{new}"), &present, &record)
        } else {
            vendor.note(format!("- record/{old}"));
            vendor.note(format!("+ record/{new}"));
            record.as_object().cloned().unwrap_or_default()
        };
        if !fields.is_empty() {
            fields.insert("id".to_owned(), present["id"].clone());
            patches.push(fields);
        }
    }
    for (old, record) in present {
        vendor.note(format!("- record/{old}"));
        deletes.push(json!({ "id": record["id"] }));
    }
    let is_ruled = |name: &str| rules.keys().any(|phase| name == format!("{zone}/{phase}"));
    let mut others = rulesets.present.keys().filter(|name| !is_ruled(name));
    let remains = others.any(|name| is_kept(vendor, &format!("rules/{name}")));
    if !is_managed && !remains && kept.is_empty() {
        declared.insert(mark, marked);
    }
    for (new, record) in declared {
        vendor.note(format!("+ record/{new}"));
        posts.push(record);
    }
    for old in kept.keys() {
        vendor.note(format!("! record/{old}  is not declared"));
    }
    if !(deletes.is_empty() && patches.is_empty() && posts.is_empty()) {
        let batch = json!({ "deletes": deletes, "patches": patches, "posts": posts });
        vendor.send("POST", &format!("{path}/dns_records/batch"), batch)?;
    }

    for (phase, rules) in rules {
        let name = format!("{zone}/{phase}");
        let target = format!("{path}/rulesets/phases/{phase}/entrypoint");
        let Some(Resource { fields: now, .. }) = rulesets.present.get(&name) else {
            vendor.make(&rulesets, &name, &json!({ "rules": rules }), ("PUT", &target))?;
            continue;
        };
        vendor.update(&format!("rules/{name}"), now, &json!({ "rules": rules }), |_| {
            let rules = with_present(rules, now);
            ("PUT", target, json!({ "description": now["description"], "rules": rules }))
        })?;
    }
    vendor.delete_others(&rulesets, !is_managed, is_ruled)
}

// r[provider.repeat]
/// Returns the declared rules, each with the other fields of the present rule that it equals or that
/// has its expression.
fn with_present(rules: &[Value], ruleset: &Value) -> Value {
    let mut present = ruleset["rules"].as_array().cloned().unwrap_or_default();
    let rules = rules.iter().map(|rule| {
        let same = present.iter().position(|it| contains(it, rule));
        let same =
            same.or_else(|| present.iter().position(|it| it["expression"] == rule["expression"]));
        let mut whole = same.map_or_else(|| json!({}), |at| present.remove(at));
        for (field, value) in rule.as_object().into_iter().flatten() {
            whole[field] = value.clone();
        }
        whole
    });
    rules.collect()
}

/// Returns an error if a record that remains does not permit a declared one that is new.
// r[provider.conflict]
fn refuse_conflicts(
    zone: &str,
    new: &Records,
    kept: &Records,
    foreign: &Records,
) -> Result<(), Stop> {
    let mut conflicts = Vec::new();
    for (new, record) in new {
        let foreign = foreign.iter().filter(|(_, old)| excludes(zone, old, record));
        conflicts.extend(foreign.map(|(old, _)| {
            format!(
                "another product of Cloudflare has `record/{old}`, which excludes `record/{new}`"
            )
        }));
        let kept =
            kept.iter().filter(|(_, old)| is_same_set(old, record) || excludes(zone, old, record));
        conflicts.extend(kept.map(|(old, _)| {
            format!(
                "`record/{old}` is not declared, so `record/{new}` is not made: declare both, or \
                 run `locket deploy --delete 'record/{old}'`"
            )
        }));
    }
    if conflicts.is_empty() { Ok(()) } else { Err(Stop::Failed(conflicts.join("\n"))) }
}

/// Returns whether a present record has the name, the type and the declared value of another one,
/// whose priority can differ.
fn has_identity(present: &Value, declared: &Value) -> bool {
    let is_part = |name: &&str| !declared[*name].is_null();
    let parts = ["name", "type", "content", "data"].into_iter().filter(is_part);
    contains(present, &parts.map(|name| (name, declared[name].clone())).collect())
}

/// Returns whether two records have the same name and type.
fn is_same_set(one: &Value, other: &Value) -> bool {
    one["name"] == other["name"] && one["type"] == other["type"]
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

/// Returns whether the name of a record is that of a zone, or below it.
fn is_in(record: &Value, zone: &str) -> bool {
    let name = target(text(record, "name"));
    name.strip_suffix(zone).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// Returns the zone with the longest name that contains a record.
fn zone_of<'a>(record: &Value, zones: &'a BTreeMap<String, Zone>) -> Option<&'a String> {
    zones.keys().filter(|zone| is_in(record, zone)).max_by_key(|zone| zone.len())
}

/// Returns a record in the form in which Cloudflare
/// [stores](https://developers.cloudflare.com/dns/manage-dns-records/reference/dns-record-types/)
/// it, after its id: its name, type and value.
fn normal(mut record: Value) -> (String, Value) {
    record["name"] = target(text(&record, "name")).into();
    if let Some(name) = record["data"]["target"].as_str() {
        record["data"]["target"] = target(name).into();
    }
    if let Some(content) = record["content"].as_str() {
        record["content"] = match text(&record, "type") {
            "AAAA" => content.parse::<Ipv6Addr>().map_or(content.into(), |it| it.to_string()),
            "CNAME" | "MX" | "NS" => target(content),
            "TXT" if content.starts_with('"') => joined(content),
            "TXT" => format!("\"{}\"", content.replace('"', "\\\"")),
            _ => content.to_owned(),
        }
        .into();
    }
    (id(&record), record)
}

/// Returns a domain name in lower case and without the final dot. The root remains a dot.
fn target(name: &str) -> String {
    name.strip_suffix('.').filter(|name| !name.is_empty()).unwrap_or(name).to_lowercase()
}

/// Returns a text in several parts, such as `"a" "b"`, as one.
fn joined(content: &str) -> String {
    let mut parts = content.split("\" \"");
    let first = parts.next().unwrap_or_default().to_owned();
    // A quote after a backslash is a part of the text.
    parts.fold(first, |text, part| {
        let between = if text.ends_with('\\') { "\" \"" } else { "" };
        text + between + part
    })
}

/// Returns the name, the type and the value of a record as a text.
fn id(record: &Value) -> String {
    let part = |name| match &record[name] {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        value => Some(value.to_string()),
    };
    let value = part("content").or_else(|| part("data"));
    let parts = [part("name"), part("type"), part("priority"), value];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" ")
}

fn text<'a>(resource: &'a Value, field: &str) -> &'a str {
    resource[field].as_str().unwrap_or_default()
}
