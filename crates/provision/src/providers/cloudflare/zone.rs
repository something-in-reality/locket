//! Cloudflare zones: each declared zone and its DNS records, with a proxied CNAME to the tunnel
//! for each hostname the tunnel routes.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::client::{Client, types};
use super::declaration::{self, Declaration};
use super::{InAccount, Named, Position, name, paginate, refused, text};
use crate::Result;
use crate::pass::Pass;
use crate::resource::{Api, Resource};

/// The most zones a page of the zone list holds.
const ZONES_PER_PAGE: i64 = 50;

/// Brings each declared zone to the account, then the records of each zone the account holds.
/// `hostnames` are the tunnel's hostnames by zone, each a proxied CNAME to the tunnel `tunnel`
/// once the account holds it.
pub(super) async fn reconcile(
    pass: &mut Pass,
    account: &InAccount<'_>,
    declaration: &Declaration,
    hostnames: &BTreeMap<&str, Vec<&str>>,
    tunnel: Option<Uuid>,
) -> Result<()> {
    let declared = declaration
        .zones
        .keys()
        .map(|name| {
            let body =
                serde_json::from_value(json!({"name": name, "account": {"id": account.id}}))?;
            Ok(Named::new(name.clone(), body))
        })
        .collect::<Result<Vec<_>>>()?;
    let observed = pass.reconcile::<Zone, _>(account, &declared).await?;

    for (name, zone) in &declaration.zones {
        let Some(held) = observed.iter().find(|held| &held.key == name) else {
            continue;
        };
        let in_zone = InZone {
            client: account.client,
            id: &held.id,
            name,
        };
        let cnames = hostnames.get(name.as_str()).map_or(&[][..], Vec::as_slice);
        pass.reconcile::<Record, _>(&in_zone, &records(zone, cnames, tunnel)?)
            .await?;
    }
    Ok(())
}

/// Returns the records of `zone`: its declared records, and a proxied CNAME to the tunnel `tunnel`
/// for each of `hostnames` once it is known.
fn records(
    zone: &declaration::Zone,
    hostnames: &[&str],
    tunnel: Option<Uuid>,
) -> Result<Vec<<Record as Resource>::Declared>> {
    let cnames = tunnel.into_iter().flat_map(|tunnel| {
        hostnames
            .iter()
            .map(move |hostname| types::DnsRecordsDnsRecordPost {
                type_: "CNAME".to_owned(),
                name: (*hostname).to_owned(),
                content: format!("{tunnel}.cfargotunnel.com"),
                extra: Map::from_iter([("proxied".to_owned(), Value::Bool(true))]),
            })
    });
    zone.records
        .values()
        .cloned()
        .chain(cnames)
        .map(|body| Named::read(body, record_key))
        .collect()
}

/// Returns the key of a record read from its serialisation.
fn record_key(record: &Value) -> Option<RecordKey> {
    let kind = text(record, "type")?;
    let content = match kind.as_str() {
        "CNAME" => None,
        _ => Some(text(record, "content")?),
    };
    Some(RecordKey {
        kind,
        name: text(record, "name")?,
        content,
    })
}

/// A zone in the account. Cloudflare fixes its name and account at creation, and a zone outside
/// the declaration stays.
struct Zone;

impl Resource for Zone {
    const NAME: &'static str = "zone";
    const UPDATE: bool = false;
    type Key = String;
    type Declared = Named<String, types::ZonesPostBody>;
    type Observed = Named<String, types::ZonesZone>;

    fn declared_key(declared: &Self::Declared) -> String {
        declared.key.clone()
    }

    fn observed_key(observed: &Self::Observed) -> String {
        observed.key.clone()
    }
}

impl Api<Zone> for InAccount<'_> {
    async fn list(&self) -> Result<Vec<<Zone as Resource>::Observed>> {
        paginate(|page| async move {
            let response = self
                .client
                .zones_get()
                .account_id(self.id)
                .page(i64::from(page))
                .per_page(ZONES_PER_PAGE)
                .send()
                .await
                .map_err(refused("list zones"))?
                .into_inner();
            Ok((
                response.result,
                Position::of(response.result_info.as_ref())?,
            ))
        })
        .await?
        .into_iter()
        .map(|model| Named::read(model, name))
        .collect()
    }

    async fn create(&self, declared: &<Zone as Resource>::Declared) -> Result<()> {
        self.client
            .zones_post()
            .body(declared.model.clone())
            .send()
            .await
            .map_err(refused(format!("create zone {}", declared.key)))?;
        Ok(())
    }
}

/// The objects of one zone.
struct InZone<'a> {
    /// The authorised client.
    client: &'a Client,
    /// The zone's id.
    id: &'a str,
    /// The zone's name.
    name: &'a str,
}

/// What identifies a DNS record: its type, name and, for every type but CNAME, its content. A
/// CNAME is the only record at its name (RFC 1034 §3.6.2), so a changed target updates it in place.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RecordKey {
    /// The record type.
    kind: String,
    /// The record's hostname.
    name: String,
    /// The record's value; `None` for a CNAME.
    content: Option<String>,
}

impl fmt::Display for RecordKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.kind, self.name)?;
        if let Some(content) = &self.content {
            write!(formatter, " {content}")?;
        }
        Ok(())
    }
}

/// A DNS record of a zone. A record outside the declaration is deleted, except one Cloudflare
/// keeps read-only for another owner.
struct Record;

impl Resource for Record {
    const NAME: &'static str = "dns_record";
    const PRUNE: bool = true;
    type Key = RecordKey;
    type Declared = Named<RecordKey, types::DnsRecordsDnsRecordPost>;
    type Observed = Named<RecordKey, types::DnsRecordsDnsRecordResponse>;

    fn declared_key(declared: &Self::Declared) -> RecordKey {
        declared.key.clone()
    }

    fn observed_key(observed: &Self::Observed) -> RecordKey {
        observed.key.clone()
    }

    /// Returns false for a record Cloudflare keeps read-only, such as a Worker's custom domain.
    fn owned(observed: &Self::Observed) -> bool {
        observed
            .model
            .extra
            .get("meta")
            .and_then(|meta| meta.get("read_only"))
            != Some(&Value::Bool(true))
    }
}

impl Api<Record> for InZone<'_> {
    async fn list(&self) -> Result<Vec<<Record as Resource>::Observed>> {
        paginate(|page| async move {
            let response = self
                .client
                .dns_records_for_a_zone_list_dns_records()
                .zone_id(self.id)
                .page(i64::from(page))
                .send()
                .await
                .map_err(refused(format!("list the records of {}", self.name)))?
                .into_inner();
            Ok((
                response.result,
                Position::of(response.result_info.as_ref())?,
            ))
        })
        .await?
        .into_iter()
        .map(|model| Named::read(model, record_key))
        .collect()
    }

    async fn create(&self, declared: &<Record as Resource>::Declared) -> Result<()> {
        self.client
            .dns_records_for_a_zone_create_dns_record()
            .zone_id(self.id)
            .body(declared.model.clone())
            .send()
            .await
            .map_err(refused(format!("create record {}", declared.key)))?;
        Ok(())
    }

    async fn update(
        &self,
        observed: &<Record as Resource>::Observed,
        declared: &<Record as Resource>::Declared,
    ) -> Result<()> {
        let patch: types::DnsRecordsDnsRecordPatch =
            serde_json::from_value(serde_json::to_value(declared)?)?;
        self.client
            .dns_records_for_a_zone_patch_dns_record()
            .zone_id(self.id)
            .dns_record_id(observed.id.as_str())
            .body(patch)
            .send()
            .await
            .map_err(refused(format!("update record {}", declared.key)))?;
        Ok(())
    }

    async fn delete(&self, observed: &<Record as Resource>::Observed) -> Result<()> {
        self.client
            .dns_records_for_a_zone_delete_dns_record()
            .zone_id(self.id)
            .dns_record_id(observed.id.as_str())
            .send()
            .await
            .map_err(refused(format!("delete record {}", observed.key)))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::{record_key, records};
    use crate::providers::cloudflare::declaration::Zone;

    fn zone() -> Zone {
        toml::from_str(
            r#"
            [records.mx]
            name = "example.dev"
            type = "MX"
            content = "mx.example.dev"
            priority = 1
            "#,
        )
        .unwrap()
    }

    #[test]
    fn a_hostname_is_a_proxied_cname_to_the_tunnel() {
        let tunnel = Uuid::from_u128(0x568cb77b_4605_4b59_b302_19772ca3bd8f);
        let declared = records(&zone(), &["a.example.dev", "b.example.dev"], Some(tunnel)).unwrap();
        let keys: Vec<String> = declared
            .iter()
            .map(|record| record.key.to_string())
            .collect();
        assert_eq!(
            keys,
            [
                "MX example.dev mx.example.dev",
                "CNAME a.example.dev",
                "CNAME b.example.dev",
            ]
        );
        assert_eq!(
            serde_json::to_value(&declared[1]).unwrap(),
            json!({
                "type": "CNAME",
                "name": "a.example.dev",
                "content": "568cb77b-4605-4b59-b302-19772ca3bd8f.cfargotunnel.com",
                "proxied": true,
            })
        );
    }

    #[test]
    fn a_tunnel_the_account_lacks_routes_no_hostname() {
        let declared = records(&zone(), &["a.example.dev"], None).unwrap();
        assert_eq!(declared.len(), 1);
    }

    #[test]
    fn a_cname_is_keyed_by_its_name() {
        let key = |content: &str| {
            record_key(&json!({"type": "CNAME", "name": "a.example.dev", "content": content}))
        };
        assert_eq!(key("a.cfargotunnel.com"), key("b.cfargotunnel.com"));
    }
}
