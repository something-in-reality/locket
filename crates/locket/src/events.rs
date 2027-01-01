//! The events of the log as lines of text.

use std::{collections::BTreeMap, io::Write};

use anyhow::{Result, ensure};
use jiff::tz::TimeZone;
use locket_core::{Author, Configuration, Event, Key, Log, Position, PublicKey, Record, Signed};
use locket_runtime::Shape;

use crate::{
    deploy,
    nix::{Nix, short},
};

/// Prints the current value of each key, or follows all events whose keys start with `key`.
pub(crate) async fn print(key: Option<String>) -> Result<()> {
    let locket = deploy::open(Nix::new()?).await?;
    locket.nix.release();
    locket.wait().await;
    let deploy::Locket { key: locket, log, .. } = locket;
    let mut shapes = Shape::core().clone();
    for event in log.read(&[Shape::key("")], None).await.events {
        shapes.extend(event.decode()?.map(|shape| (event.key.id(), shape)));
    }
    let keys = key.as_ref().map_or(Ok(vec![Key::ALL]), |key| keys(key, &shapes))?;
    let mut after = key.map(|_| Position::from(0));
    loop {
        let page = log.read(&keys, after).await;
        for event in &page.events {
            let line = line(event, &shapes, &locket.public());
            // The reader of a pipe can end first.
            if writeln!(std::io::stdout(), "{line}").is_err() {
                return Ok(());
            }
        }
        if after.replace(page.position).is_none() {
            return Ok(());
        }
    }
}

/// Returns the keys that the user means by `key`, whose type can be without a version.
fn keys(key: &str, shapes: &BTreeMap<String, Shape>) -> Result<Vec<Key>> {
    let (ty, id) = key.split_at(key.find('/').unwrap_or(key.len()));
    let known = shapes.keys().map(String::as_str);
    let known = known.chain([Signed::<Configuration>::TYPE, Shape::TYPE]);
    let known = known.filter(|it| *it == ty || it.split('@').next() == Some(ty));
    let keys: Vec<_> = known.map(|ty| format!("{ty}{id}").into()).collect();
    ensure!(!keys.is_empty(), "there is no event type `{ty}`: `locket log` prints those in use");
    Ok(keys)
}

/// Returns the time, the author, the key and the value of an event.
fn line(event: &Event, shapes: &BTreeMap<String, Shape>, locket: &PublicKey) -> String {
    let time = TimeZone::system().to_datetime(event.time).strftime("%F %T");
    let author = match &event.author {
        Author::Locket => "locket".to_owned(),
        Author::Host(host) => host.to_string(),
        Author::App(call, host) => format!("{}@{host}", call.app),
    };
    let value = match (&event.value, event.decode::<Signed<Configuration>>()) {
        (None, _) => "removed".to_owned(),
        (_, Ok(Some(signed))) => signed.verify(locket).map_or_else(
            |error| error.to_string(),
            |it| format!("deployment {}, commit {}", it.number, short(&it.commit)),
        ),
        (Some(value), _) => {
            let text = shapes.get(event.key.type_name()).map(|shape| shape.print(value));
            text.and_then(Result::ok).unwrap_or_default()
        }
    };
    let key = event.key.to_string();
    format!("{time}  {author:<12}  {key:<28}  {value}").trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use locket_core::{Encoded, Outcome, SecretKey, Switched};

    use super::*;

    #[test]
    fn a_type_is_found_without_its_version() {
        let shape = Shape::core()["switched@1"].clone();
        let shapes =
            ["order@1", "order@2", "order-line@1"].map(|ty| (ty.to_owned(), shape.clone()));
        let find = |key| keys(key, &shapes.clone().into()).map_err(|error| error.to_string());

        assert_eq!(find("order").unwrap(), ["order@1".into(), "order@2".into()]);
        assert_eq!(find("order@2/17").unwrap(), ["order@2/17".into()]);
        assert_eq!(find("configuration").unwrap(), ["configuration@1".into()]);
        assert!(find("orders").unwrap_err().starts_with("there is no event type `orders`"));
    }

    #[test]
    fn a_line_has_the_author_the_key_and_the_value() {
        let locket = SecretKey::generate();
        let declared = Encoded::new(&());
        let (hosts, commit) = (BTreeMap::new(), "9c1d07e55".to_owned());
        let configuration = Configuration { number: 3, hosts, declared, commit };
        let line = |author, key: Key, value: Option<Encoded>| {
            let (position, time) = (1.into(), jiff::Timestamp::UNIX_EPOCH);
            let event = Event { key, value, position, time, author };
            line(&event, Shape::core(), &locket.public())[19..].to_owned()
        };

        let server = || Author::Host("server".parse().unwrap());
        let switched = Switched { number: 3, outcome: Outcome::CameBack("no boot".into()) };
        assert_eq!(
            line(server(), Switched::key("server"), Some(Encoded::new(&switched))),
            "  server        switched@1/server             {number: 3, outcome: came-back(\"no boot\")}"
        );
        let key = Signed::<Configuration>::key("");
        let signed = Encoded::new(&Signed::new(&configuration, &locket));
        assert_eq!(
            line(Author::Locket, key, Some(signed)),
            "  locket        configuration@1               deployment 3, commit 9c1d07e"
        );
        assert_eq!(
            line(server(), "connected@1/laptop".into(), None),
            "  server        connected@1/laptop            removed"
        );
    }
}
