//! The 012 app function: `handle: event → effects`. The host owns the loop and the offsets —
//! Ok commits, Err redelivers, and every effect goes through a world import. This example
//! exercises all three granted capabilities: it decodes a reading, projects it into the
//! exported schema keyed by event id (redelivery-safe), and produces the site's new total.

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
    fn handle(message: Message) -> Result<(), Error> {
        let reading = decode(&message)?;
        let offset = offset(&message)?;

        let db = Connection::open("write").map_err(|e| Error::Other(format!("open: {e:?}")))?;
        db.execute(
            "INSERT INTO reading (event_offset, site, kwh) VALUES ($1, $2, $3) \
             ON CONFLICT (event_offset) DO NOTHING",
            &[
                ParameterValue::Int64(offset),
                ParameterValue::Str(reading.site.clone()),
                ParameterValue::Int64(reading.kwh),
            ],
        )
        .map_err(|e| Error::Other(format!("project: {e:?}")))?;

        let rows = db
            .query(
                "SELECT COALESCE(SUM(kwh), 0)::BIGINT FROM reading WHERE site = $1",
                &[ParameterValue::Str(reading.site.clone())],
            )
            .map_err(|e| Error::Other(format!("total: {e:?}")))?;
        let kwh = match rows.rows.first().and_then(|row| row.first()) {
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

fn decode(message: &Message) -> Result<messages::Reading, Error> {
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
