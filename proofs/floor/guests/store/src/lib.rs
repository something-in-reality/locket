//! A log over redb in its preopened `/state`: one long-lived instance appends each batch in one
//! durable transaction and reads records back by offset.
//!
//! A transaction is opened, written and committed with no `.await` between: the instance's other
//! calls run only between transactions.

use std::sync::OnceLock;

use redb::{Database, ReadableDatabase as _, ReadableTable as _, ReadableTableMetadata as _, TableDefinition, TableError};
use wire::{Reply, Request};

wit_bindgen::generate!({ path: "wit", world: "floor:store/guest" });

/// The records, by offset.
const RECORDS: TableDefinition<u64, &[u8]> = TableDefinition::new("records");

/// The database, in the directory the kernel preopens.
const PATH: &str = "/state/log.redb";

struct Store;

export!(Store);

impl Guest for Store {
    async fn answer(request: Vec<u8>) -> Result<Vec<u8>, String> {
        let request: Request = wire::decode(&request).map_err(|error| error.to_string())?;
        let reply = answer(database()?, request).map_err(|error| error.to_string())?;
        Ok(wire::encode(&reply))
    }
}

/// Returns the database, opened or created at the first call.
fn database() -> Result<&'static Database, String> {
    static DATABASE: OnceLock<Database> = OnceLock::new();
    if let Some(database) = DATABASE.get() {
        return Ok(database);
    }
    let database = Database::create(PATH).map_err(|error| error.to_string())?;
    Ok(DATABASE.get_or_init(|| database))
}

/// Answers `request` from `database`.
fn answer(database: &Database, request: Request) -> Result<Reply, redb::Error> {
    match request {
        Request::Append(records) => {
            let transaction = database.begin_write()?;
            let first = {
                let mut table = transaction.open_table(RECORDS)?;
                let first = table.last()?.map_or(0, |(offset, _)| offset.value() + 1);
                for (offset, record) in (first..).zip(&records) {
                    table.insert(offset, record.as_slice())?;
                }
                first
            };
            transaction.commit()?;
            Ok(Reply::Appended(first))
        }
        Request::Read(offset) => {
            let transaction = database.begin_read()?;
            let table = match transaction.open_table(RECORDS) {
                Ok(table) => table,
                Err(TableError::TableDoesNotExist(_)) => return Ok(Reply::Record(None)),
                Err(error) => return Err(error.into()),
            };
            let record = table.get(offset)?.map(|record| record.value().to_vec());
            Ok(Reply::Record(record))
        }
        Request::Count => {
            let transaction = database.begin_read()?;
            let count = match transaction.open_table(RECORDS) {
                Ok(table) => table.len()?,
                Err(TableError::TableDoesNotExist(_)) => 0,
                Err(error) => return Err(error.into()),
            };
            Ok(Reply::Count(count))
        }
    }
}
