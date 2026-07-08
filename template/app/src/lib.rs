//! The 012 app function: `handle: event → effects`, async-native — awaits suspend into the
//! host's scheduler over the 0.3 ABI. The host owns the loop and the offsets — Ok commits,
//! Err redelivers, and every effect goes through a world import. This example exercises all
//! three granted capabilities: it decodes a reading, projects it into the exported schema
//! keyed by event id (redelivery-safe), and produces the site's new total.

wit_bindgen::generate!({
    path: "interface/wit",
    world: "app",
    generate_all,
});

// Machine-owned derivations (build.rs): topic constants + content_type from app.toml,
// message types from interface/messages.
mod manifest {
    include!(concat!(env!("OUT_DIR"), "/manifest.rs"));
}
mod messages {
    include!(concat!(env!("OUT_DIR"), "/messages.rs"));
}

use exports::wasi::messaging::incoming_handler::{Error, Guest, Message};
use prost::Message as _;
use spin::postgres::postgres::{Connection, DbValue, ParameterValue};
use wasi::messaging::producer;
use wasi::messaging::types::{Client, Message as Outgoing};

struct App;

impl Guest for App {
    async fn handle(message: Message) -> Result<(), Error> {
        let reading = decode(&message)?;
        let offset = offset(&message)?;

        let db = Connection::open_async("write".into())
            .await
            .map_err(|e| Error::Other(format!("open: {e:?}")))?;
        db.execute_async(
            "INSERT INTO reading (event_offset, site, kwh) VALUES ($1, $2, $3) \
             ON CONFLICT (event_offset) DO NOTHING"
                .into(),
            vec![
                ParameterValue::Int64(offset),
                ParameterValue::Str(reading.site.clone()),
                ParameterValue::Int64(reading.kwh),
            ],
        )
        .await
        .map_err(|e| Error::Other(format!("project: {e:?}")))?;

        // A read is three ends: the columns, a host-fed stream of rows, and a completion
        // future carrying any late error.
        let (_columns, rows, done) = db
            .query_async(
                "SELECT COALESCE(SUM(kwh), 0)::BIGINT FROM reading WHERE site = $1".into(),
                vec![ParameterValue::Str(reading.site.clone())],
            )
            .await
            .map_err(|e| Error::Other(format!("total: {e:?}")))?;
        let rows = rows.collect().await;
        done.await
            .map_err(|e| Error::Other(format!("total: {e:?}")))?;
        let kwh = match rows.first().and_then(|row| row.first()) {
            Some(DbValue::Int64(kwh)) => *kwh,
            other => return Err(Error::Other(format!("total is not int64: {other:?}"))),
        };

        let total = messages::Total {
            site: reading.site,
            kwh,
        };
        let out = Outgoing::new(&total.encode_to_vec());
        out.set_content_type(&manifest::content_type::<messages::Total>());
        let client = Client::connect("log").map_err(|e| Error::Other(format!("{e:?}")))?;
        producer::send(&client, manifest::produce::TOTALS, out)
            .map_err(|e| Error::Other(format!("produce: {e:?}")))
    }
}

/// The vendored contract: the guest matches on the topic (guest.wit), then on the payload's
/// declared message type — both named only through the manifest's generated constants.
fn decode(message: &Message) -> Result<messages::Reading, Error> {
    let topic = message.topic();
    if topic.as_deref() != Some(manifest::consume::READINGS) {
        return Err(Error::Other(format!("unexpected topic: {topic:?}")));
    }
    let content_type = message
        .content_type()
        .ok_or_else(|| Error::Other("event carries no content type".into()))?;
    let want = manifest::content_type::<messages::Reading>();
    if content_type != want {
        return Err(Error::Other(format!("expected {want}, got {content_type}")));
    }
    messages::Reading::decode(message.data().as_slice())
        .map_err(|e| Error::Other(format!("decode: {e}")))
}

/// The event id, delivered as message metadata — the projection key that makes
/// at-least-once idempotent.
fn offset(message: &Message) -> Result<i64, Error> {
    message
        .metadata()
        .unwrap_or_default()
        .iter()
        .find(|(k, _)| k == "offset")
        .and_then(|(_, v)| v.parse().ok())
        .ok_or_else(|| Error::Other("event carries no offset".into()))
}

export!(App);
