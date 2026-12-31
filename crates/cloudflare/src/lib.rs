//! The provider of zones at [Cloudflare](https://developers.cloudflare.com/api/): their settings,
//! DNS records and rules.

use std::{collections::BTreeMap, net::Ipv6Addr};

use locket_provider::{IDENTITY, Kind, Resource, Stop, Vendor, added, contains};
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

/// What a zone has.
struct Present {
    /// The target of the zone.
    path: String,
    rulesets: Kind,
    records: Records,
    /// The declared ones of the settings.
    settings: Value,
    bots: Value,
}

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
    vendor.delete_others(&all, |_| true, |name| zones.contains_key(name))?;
    if let Some(name) = zones.keys().find(|name| !all.present.contains_key(*name)) {
        return Err(Stop::Failed(format!(
            "the token does not reach a zone `{name}`: add the domain at Cloudflare, which prints \
             the nameservers for its registrar"
        )));
    }
    // Before the records are known, which can take a while.
    let present = zones.iter().map(|(name, zone)| read(vendor, name, zone, &all));
    let present = present.collect::<Result<Vec<_>, _>>()?;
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
    for ((name, zone), present) in zones.iter().zip(present) {
        let records = records.iter().filter(|(_, zone)| *zone == Some(name));
        let records = records.map(|(record, _)| normal((*record).clone())).collect();
        apply(vendor, name, zone, present, records)?;
    }
    Ok(())
}

/// Returns what a zone has.
fn read(vendor: &mut Vendor, name: &str, zone: &Zone, all: &Kind) -> Result<Present, Stop> {
    let path = all.present[name].target.clone();
    let mut rulesets = Kind { name: "rules", present: BTreeMap::new() };
    for ruleset in vendor.list(&format!("{path}/rulesets?per_page=50"), "/result")? {
        if ruleset["kind"] == "zone" {
            let target = format!("{path}/rulesets/{}", text(&ruleset, "id"));
            let fields = vendor.get(&target)?["result"].take();
            let name = format!("{name}/{}", text(&ruleset, "phase"));
            rulesets.present.insert(name, Resource { target, fields });
        }
    }
    let records = vendor.list(&format!("{path}/dns_records?per_page=5000"), "/result")?;
    let records = records.into_iter().map(normal).collect();
    let mut settings = json!({});
    for setting in zone.settings.keys() {
        settings[setting] =
            vendor.get(&format!("{path}/settings/{setting}"))?["result"]["value"].take();
    }
    let mut bots = Value::Null;
    if !zone.bots.is_empty() {
        bots = vendor.get(&format!("{path}/bot_management"))?["result"].take();
    }
    Ok(Present { path, rulesets, records, settings, bots })
}

// r[provider.names]
/// Makes the settings, the records and the rules of a zone the declared ones.
fn apply(
    vendor: &mut Vendor,
    zone: &str,
    Zone { settings, bots, rules, .. }: &Zone,
    Present { path, rulesets, records: mut present, settings: old, bots: old_bots }: Present,
    mut declared: Records,
) -> Result<(), Stop> {
    let mark = json!({ "name": format!("_locket.{zone}"), "type": "TXT", "content": MANAGED });
    let (mark, marked) = normal(mark);
    let is_managed = present.remove(&mark).is_some();
    let is_kept = |vendor: &Vendor, id: &str| !is_managed && !vendor.may_delete(id);

    // Each declared record that a present one becomes.
    let mut pairs = Vec::new();
    let mut pair =
        |declared: &mut Records, present: &mut Records, is: fn(&Value, &Value) -> bool| {
            declared.retain(|_, new| {
                let old = present.iter().find(|(_, old)| is(old, new)).map(|(old, _)| old.clone());
                let old = old.and_then(|old| present.remove_entry(&old));
                let is_new = old.is_none();
                pairs.extend(old.map(|old| (old, new.clone())));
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
        vendor.update(&id, &old, &json!({ setting: value }), |_| {
            ("PATCH", format!("{path}/settings/{setting}"), json!({ "value": value }))
        })?;
    }
    if !bots.is_empty() {
        let (target, bots) = (format!("{path}/bot_management"), Value::from(bots.clone()));
        vendor.update(&id, &old_bots, &bots, |_| ("PUT", target, bots.clone()))?;
    }

    // r[provider.atomic]
    let (mut deletes, mut patches, mut posts) = (Vec::new(), Vec::new(), Vec::new());
    for ((old, present), record) in pairs {
        let id = format!("record/{old}");
        if !has_identity(&present, &record) && vendor.may_delete(&id) {
            vendor.note(format!("- {id}"));
        }
        let mut changed = vendor.compare(&id, &present, &record);
        if !changed.is_empty() {
            changed.insert("id".to_owned(), present["id"].clone());
            patches.push(changed);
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
        vendor.note(added(&format!("record/{new}"), &record));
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
        let now = rulesets.present.get(&name).map_or(&Value::Null, |it| &it.fields);
        let rules = merged(&now["rules"], &rules.clone().into());
        let ruleset = json!({ "description": text(now, "description"), "rules": rules });
        vendor.make(&rulesets, &name, &ruleset, ("PUT", &target))?;
    }
    vendor.delete_others(&rulesets, |_| !is_managed, is_ruled)
}

// r[provider.repeat]
/// Returns the declared value with the fields of the present one that are not declared, at every
/// depth. An item of a list is that which it equals, or that with its expression or `id`.
fn merged(present: &Value, declared: &Value) -> Value {
    match (present, declared) {
        (Value::Object(now), Value::Object(new)) => {
            let new = new.iter().map(|(name, it)| (name.clone(), merged(&present[name], it)));
            now.clone().into_iter().chain(new).collect()
        }
        (Value::Array(now), Value::Array(new)) => {
            let mut now = now.clone();
            let new = new.iter().map(|new| {
                let keys = ["expression", "id"].into_iter().filter(|key| !new[key].is_null());
                let is_same = |it: &Value| keys.clone().any(|key| it[key] == new[key]);
                let same = now.iter().position(|it| contains(it, new));
                let same = same.or_else(|| now.iter().position(is_same));
                merged(&same.map_or(Value::Null, |at| now.remove(at)), new)
            });
            new.collect()
        }
        _ => declared.clone(),
    }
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
        let excludes = |old: &Value| excludes(zone, old, record);
        for (old, _) in foreign.iter().filter(|(_, old)| excludes(old)) {
            conflicts.push(format!(
                "another product of Cloudflare has `record/{old}`, which excludes `record/{new}`"
            ));
        }
        for (old, _) in kept.iter().filter(|(_, old)| is_same_set(old, record) || excludes(old)) {
            conflicts.push(format!(
                "`record/{old}` is not declared, so `record/{new}` is not made: declare both, or \
                 run `locket deploy --delete 'record/{old}'`"
            ));
        }
    }
    if conflicts.is_empty() { Ok(()) } else { Err(Stop::Failed(conflicts.join("\n"))) }
}

/// Returns whether a present record has the name, the type and the declared value of another one,
/// whose priority can differ.
fn has_identity(present: &Value, declared: &Value) -> bool {
    let parts = IDENTITY.into_iter().filter(|name| !declared[name].is_null());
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
    let value = if record["content"].is_null() { "data" } else { "content" };
    let parts = ["name", "type", "priority", value].map(|name| &record[name]);
    let parts = parts.into_iter().filter(|part| !part.is_null());
    let parts = parts.map(|part| part.as_str().map_or_else(|| part.to_string(), str::to_owned));
    parts.collect::<Vec<_>>().join(" ")
}

fn text<'a>(resource: &'a Value, field: &str) -> &'a str {
    resource[field].as_str().unwrap_or_default()
}
