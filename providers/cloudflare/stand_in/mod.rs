//! A Cloudflare account, served over Cloudflare's API.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::providers::{Failures, Provider, Refusal, answer, bearer, body, numbered, with};

/// The name of the zone in the StandIn account.
pub const ZONE: &str = "example.org";

/// A StandIn account.
#[derive(Debug)]
pub struct StandIn {
    pub token: String,
    pub zones: BTreeMap<String, Zone>,
    pub records: Vec<Value>,
    pub next: u64,
    pub requests: Vec<(Method, String)>,
    pub(crate) failures: Failures,
}

/// A zone of a [`StandIn`] account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    pub name: String,
    pub settings: BTreeMap<String, Value>,
    pub bot_management: Value,
}

impl Zone {
    /// Creates the zone `name`, with no settings.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Zone {
        Zone {
            name: name.into(),
            settings: BTreeMap::new(),
            bot_management: json!({}),
        }
    }
}

impl Default for StandIn {
    fn default() -> StandIn {
        StandIn {
            token: "cloudflare-token".to_owned(),
            zones: BTreeMap::from([("z1".to_owned(), Zone::new(ZONE))]),
            records: Vec::new(),
            next: 0,
            requests: Vec::new(),
            failures: Failures::default(),
        }
    }
}

impl Provider for StandIn {
    fn names(&self) -> &'static [&'static str] {
        &["api.cloudflare.com"]
    }

    fn token(&self) -> String {
        self.token.clone()
    }

    fn failures(&self) -> &Failures {
        &self.failures
    }

    fn failures_mut(&mut self) -> &mut Failures {
        &mut self.failures
    }

    fn requests(&self) -> &[(Method, String)] {
        &self.requests
    }

    fn resources(&self) -> Vec<String> {
        let records = self.records.iter().map(|record| {
            let (kind, name, content) = (&record["type"], &record["name"], &record["content"]);
            format!("record {kind} {name} {content}")
        });
        let settings = (self.zones.values())
            .flat_map(|zone| zone.settings.keys().map(|id| format!("setting {id}")));
        let mut resources: Vec<String> = records.chain(settings).collect();
        resources.sort();
        resources
    }

    fn answer(&mut self, request: &http::Request<Bytes>, now: Duration) -> http::Response<Bytes> {
        if let Some(refusal) = self.failures.refusal(now) {
            let (status, code, message) = match refusal {
                Refusal::Limited { .. } => (
                    StatusCode::TOO_MANY_REQUESTS,
                    971,
                    "Please wait and consider throttling your request speed",
                ),
                Refusal::Unavailable => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    10000,
                    "Service Unavailable",
                ),
            };
            let errors = json!([{ "code": code, "message": message }]);
            let refused = answer(
                status,
                &json!({ "success": false, "errors": errors, "result": null }),
            );
            return match refusal {
                Refusal::Limited { after, .. } => with(
                    refused,
                    header::RETRY_AFTER,
                    &Refusal::seconds(after).to_string(),
                ),
                Refusal::Unavailable => refused,
            };
        }
        let path = request
            .uri()
            .path()
            .trim_start_matches("/client/v4/")
            .to_owned();
        self.requests.push((request.method().clone(), path.clone()));
        if bearer(request) != Some(self.token.as_str()) {
            let errors = json!([{ "code": 10000, "message": "Authentication error" }]);
            let refused = json!({ "success": false, "errors": errors, "result": null });
            return answer(StatusCode::UNAUTHORIZED, &refused);
        }
        let named =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .find(|(key, _)| key == "name")
                .map(|(_, name)| name.into_owned());
        let ok = |result: Value| {
            answer(
                StatusCode::OK,
                &json!({ "success": true, "errors": [], "result": result }),
            )
        };
        let number = numbered(request, "page").unwrap_or(1).max(1);
        let failures = &self.failures;
        let list = |result: Vec<Value>| {
            let size = failures.size();
            let pages = match size {
                usize::MAX => 1,
                size => result.len().div_ceil(size).max(1),
            };
            let (result, _) = failures.page(result, (number - 1).saturating_mul(size));
            let info = json!({ "page": number, "total_pages": pages });
            let body =
                json!({ "success": true, "errors": [], "result": result, "result_info": info });
            answer(StatusCode::OK, &body)
        };
        let segments: Vec<&str> = path.split('/').collect();
        let unrouted = || {
            answer(
                StatusCode::NOT_FOUND,
                &json!({ "errors": [{ "code": 7003, "message": "No route for that URI" }] }),
            )
        };
        if let ["zones", zone, ..] = segments.as_slice()
            && !self.zones.contains_key(*zone)
        {
            return unrouted();
        }
        match (request.method().clone(), segments.as_slice()) {
            (Method::GET, ["zones"]) => list(
                self.zones
                    .iter()
                    .filter(|(_, zone)| named.as_ref().is_none_or(|named| *named == zone.name))
                    .map(|(id, zone)| json!({ "id": id, "name": zone.name }))
                    .collect(),
            ),
            (Method::GET, ["zones", zone, "settings"]) => list(
                self.zones[*zone]
                    .settings
                    .iter()
                    .map(|(id, value)| json!({ "id": id, "value": value, "editable": true }))
                    .collect(),
            ),
            (Method::GET, ["zones", zone, "settings", id]) => {
                match self.zones[*zone].settings.get(*id) {
                    Some(value) => ok(json!({ "id": id, "value": value })),
                    None => answer(
                        StatusCode::NOT_FOUND,
                        &json!({ "errors": [{ "code": 1003, "message": "Invalid or missing zone setting" }] }),
                    ),
                }
            }
            (Method::PATCH, ["zones", zone, "settings", id]) => {
                let value = body(request)["value"].clone();
                if let Some(zone) = self.zones.get_mut(*zone) {
                    zone.settings.insert((*id).to_owned(), value.clone());
                }
                ok(json!({ "id": id, "value": value }))
            }
            (Method::GET, ["zones", zone, "bot_management"]) => {
                ok(self.zones[*zone].bot_management.clone())
            }
            (Method::PUT, ["zones", zone, "bot_management"]) => {
                let zone = self.zones.get_mut(*zone);
                let existing = zone.and_then(|zone| zone.bot_management.as_object_mut());
                if let (Some(existing), Value::Object(fields)) = (existing, body(request)) {
                    existing.extend(fields);
                }
                ok(self.zones[segments[1]].bot_management.clone())
            }
            (Method::GET, ["zones", zone, "dns_records"]) => list(
                self.records
                    .iter()
                    .filter(|record| record["zone_id"] == *zone)
                    .cloned()
                    .collect(),
            ),
            (Method::POST, ["zones", zone, "dns_records"]) => {
                let written = body(request);
                if let Some(refused) = self.refused(zone, None, &written) {
                    return refused;
                }
                let mut record = written.clone();
                record["id"] = json!(self.unused());
                record["zone_id"] = json!(zone);
                self.records.push(record.clone());
                ok(record)
            }
            (Method::PATCH, ["zones", zone, "dns_records", id]) => {
                let written = body(request);
                if let Some(refused) = self.refused(zone, Some(id), &written) {
                    return refused;
                }
                let found = self
                    .records
                    .iter_mut()
                    .find(|record| record["id"] == *id && record["zone_id"] == *zone);
                match found {
                    Some(record) => {
                        let (id, zone) = (record["id"].clone(), record["zone_id"].clone());
                        *record = written;
                        record["id"] = id;
                        record["zone_id"] = zone;
                        ok(record.clone())
                    }
                    None => answer(
                        StatusCode::NOT_FOUND,
                        &json!({ "errors": [{ "code": 81044, "message": "Record does not exist." }] }),
                    ),
                }
            }
            (Method::DELETE, ["zones", zone, "dns_records", id]) => {
                self.records
                    .retain(|record| record["id"] != *id || record["zone_id"] != *zone);
                ok(json!({ "id": id }))
            }
            _ => unrouted(),
        }
    }

    fn resolve(&self, name: &str) -> Vec<IpAddr> {
        let zoned = |record: &Value| {
            self.zones.iter().any(|(id, zone)| {
                let within = name == zone.name || name.ends_with(&format!(".{}", zone.name));
                record["zone_id"] == *id && within
            })
        };
        let addressed = self.records.iter().filter(|record| {
            record["name"] == name
                && ["A", "AAAA"].contains(&record["type"].as_str().unwrap_or_default())
        });
        let addressed = addressed.filter(|record| zoned(record));
        let addresses = addressed.filter_map(|record| record["content"].as_str()?.parse().ok());
        addresses.collect()
    }
}

/// Returns the record types of an address or an alias, of which a name may have either but not
/// both, and none where it has an `NS` record.
const RESOLVED: [&str; 3] = ["A", "AAAA", "CNAME"];

/// Returns the code and message with which StandIn refuses `written`, a record of a zone, beside
/// the zone's other records `others`, or `None` if it accepts it ([same name], [`NS`]).
///
/// [same name]: https://developers.cloudflare.com/dns/manage-dns-records/troubleshooting/records-with-same-name/
/// [`NS`]: https://developers.cloudflare.com/dns/manage-dns-records/troubleshooting/existing-ns-record/
fn clash<'a>(
    others: impl Iterator<Item = &'a Value>,
    written: &Value,
) -> Option<(u32, &'static str)> {
    fn text<'a>(record: &'a Value, field: &str) -> &'a str {
        record[field].as_str().unwrap_or_default()
    }
    let kind = text(written, "type");
    let resolved = RESOLVED.contains(&kind);
    others
        .filter(|other| text(other, "name").eq_ignore_ascii_case(text(written, "name")))
        .find_map(|other| {
            let beside = text(other, "type");
            let alias = [beside, kind].contains(&"CNAME");
            let same = |field: &str| other[field] == written[field];
            if beside == kind && same("content") && same("data") {
                Some((81058, "An identical record already exists."))
            } else if resolved && RESOLVED.contains(&beside) && alias {
                let message = "An A, AAAA, or CNAME record with that host already exists.";
                Some((81053, message))
            } else if resolved && beside == "NS" {
                Some((81056, "NS records with that host already exist."))
            } else {
                None
            }
        })
}

impl StandIn {
    fn refused(
        &self,
        zone: &str,
        own: Option<&str>,
        written: &Value,
    ) -> Option<http::Response<Bytes>> {
        let others = self.records.iter();
        let others =
            others.filter(|record| record["zone_id"] == *zone && record["id"].as_str() != own);
        let (code, message) = clash(others, written)?;
        let errors = json!([{ "code": code, "message": message }]);
        let refused = json!({ "success": false, "errors": errors, "result": null });
        Some(answer(StatusCode::BAD_REQUEST, &refused))
    }

    fn unused(&mut self) -> String {
        loop {
            self.next += 1;
            let id = format!("r{}", self.next);
            if self.records.iter().all(|record| record["id"] != *id) {
                return id;
            }
        }
    }

    /// Adds a record to [`ZONE`] with the comment `comment`.
    pub fn add(&mut self, kind: &str, name: &str, content: &str, comment: Option<&str>) {
        let id = self.unused();
        let record = json!({ "id": id, "zone_id": "z1", "type": kind, "name": name, "content": content, "ttl": 1, "comment": comment });
        self.records.push(record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::request;

    fn written(
        cloudflare: &mut StandIn,
        (method, path): (Method, &str),
        record: &Value,
    ) -> (StatusCode, Option<u64>) {
        let uri = format!("https://api.cloudflare.com/client/v4/{path}");
        let request = request(method, &uri, &cloudflare.token, record);
        let response = cloudflare.answer(&request, Duration::ZERO);
        let body: Value = serde_json::from_slice(response.body()).expect("JSON");
        (response.status(), body["errors"][0]["code"].as_u64())
    }

    fn record(kind: &str, name: &str, content: &str) -> Value {
        json!({ "type": kind, "name": name, "content": content })
    }

    const ACCEPTED: (StatusCode, Option<u64>) = (StatusCode::OK, None);

    #[test]
    fn a_name_has_a_cname_or_addresses_but_not_both() {
        let refused = (StatusCode::BAD_REQUEST, Some(81053));
        let records = (Method::POST, "zones/z1/dns_records");
        let table = [
            ("CNAME", "A", refused),
            ("CNAME", "AAAA", refused),
            ("CNAME", "CNAME", refused),
            ("CNAME", "TXT", ACCEPTED),
            ("A", "CNAME", refused),
            ("AAAA", "CNAME", refused),
            ("A", "A", ACCEPTED),
            ("A", "AAAA", ACCEPTED),
            ("TXT", "CNAME", ACCEPTED),
        ];
        for (has, written_beside, expected) in table {
            let mut cloudflare = StandIn::default();
            cloudflare.add(has, "www.example.org", "one", None);
            let beside = record(written_beside, "WWW.example.org", "two");
            let answered = written(&mut cloudflare, records.clone(), &beside);
            assert_eq!(answered, expected, "{written_beside} beside {has}");
            let elsewhere = record(written_beside, "blog.example.org", "two");
            assert_eq!(
                written(&mut cloudflare, records.clone(), &elsewhere),
                ACCEPTED
            );
        }
    }

    #[test]
    fn a_name_with_an_ns_record_takes_no_address_and_no_cname() {
        let table = [("A", 81056), ("AAAA", 81056), ("CNAME", 81056)];
        for (kind, code) in table {
            let mut cloudflare = StandIn::default();
            cloudflare.add("NS", "sub.example.org", "ns.example.net", None);
            let beside = record(kind, "sub.example.org", "192.0.2.1");
            let answered = written(
                &mut cloudflare,
                (Method::POST, "zones/z1/dns_records"),
                &beside,
            );
            assert_eq!(answered, (StatusCode::BAD_REQUEST, Some(code)));
        }
    }

    #[test]
    fn a_changed_record_is_compared_with_the_zones_other_records() {
        let mut cloudflare = StandIn::default();
        cloudflare.add("A", "www.example.org", "192.0.2.1", None);
        cloudflare.add("A", "www.example.org", "192.0.2.2", None);
        let own = (Method::PATCH, "zones/z1/dns_records/r1");
        let same = record("A", "www.example.org", "192.0.2.1");
        assert_eq!(written(&mut cloudflare, own.clone(), &same), ACCEPTED);
        let other = record("A", "www.example.org", "192.0.2.2");
        let identical = (StatusCode::BAD_REQUEST, Some(81058));
        assert_eq!(written(&mut cloudflare, own, &other), identical);
    }

    #[test]
    fn each_zone_has_its_own_records_and_settings() {
        let mut cloudflare = StandIn::default();
        let other = Zone::new("example.net");
        cloudflare.zones.insert("z2".to_owned(), other);
        cloudflare.add("CNAME", "www", "one", None);
        let beside = record("A", "www", "192.0.2.1");
        let records = (Method::POST, "zones/z2/dns_records");
        assert_eq!(written(&mut cloudflare, records, &beside), ACCEPTED);
        let ssl = (Method::PATCH, "zones/z2/settings/ssl");
        assert_eq!(
            written(&mut cloudflare, ssl, &json!({ "value": "full" })),
            ACCEPTED
        );
        let settings = |id: &str| cloudflare.zones[id].settings.get("ssl").cloned();
        assert_eq!(
            [settings("z1"), settings("z2")],
            [None, Some(json!("full"))]
        );
        let missing = (Method::GET, "zones/z3/dns_records");
        let (status, _) = written(&mut cloudflare, missing, &Value::Null);
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
