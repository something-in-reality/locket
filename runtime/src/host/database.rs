//! spin:postgres host-side: `open` takes a role noun and returns a connection the host
//! authenticated — credentials-as-capability made concrete. The guest never sees an address,
//! a user, or anything secret-shaped.

// The error type is the vendored WIT's, size included; boxing it here would fork the
// generated signatures.
#![allow(clippy::result_large_err)]

use std::path::PathBuf;
use std::sync::Arc;

use bytes::BytesMut;
use tokio_postgres::types::{IsNull, ToSql, Type, to_sql_checked};
use wasmtime::component::{Accessor, FutureReader, HasSelf, Resource, StreamReader};

use super::wit_postgres::{
    Column, DbDataType, DbError, DbValue, Error, Host, HostConnection as HostConnectionTrait,
    HostConnectionWithStore, ParameterValue, QueryError, Row, RowSet,
};
use super::{Effect, SqlEffect, State};
use crate::manifest::Role;

/// The mesh's database wire: the postgres protocol on one iroh bidi stream, bridged to the
/// server's loopback only at its home.
pub const ALPN: &[u8] = b"012/database/0";

/// An open, authenticated connection. Dropping the client closes the connection and ends its
/// spawned driver. Shared (`Arc`) so the async funcs can clone it out of the resource table
/// and await off the store.
pub struct HostConnection {
    client: Arc<tokio_postgres::Client>,
}

/// How the host reaches postgres, credential in hand. `Mesh` is the deployed shape: dial the
/// database member on the database ALPN and hand tokio_postgres the joined bidi stream —
/// no loopback carry anywhere; the password is delivered beside the unit like log.token, so
/// the seed-derived leaf drops into that file without touching this seam. `Socket` is the
/// harness's ephemeral server, trust-authenticated over a unix socket.
pub enum Connector {
    Mesh {
        endpoint: iroh::Endpoint,
        to: iroh::EndpointAddr,
        secrets: PathBuf,
        app: String,
    },
    Socket {
        dir: PathBuf,
        database: String,
    },
}

impl Connector {
    pub async fn connect(&self, role: Role) -> Result<tokio_postgres::Client, Error> {
        let failed = |e: &dyn std::fmt::Display| Error::ConnectionFailed(e.to_string());
        match self {
            Connector::Mesh {
                endpoint,
                to,
                secrets,
                app,
            } => {
                let credential = secrets.join(format!("{app}.{}", role.noun()));
                let password =
                    zeroize::Zeroizing::new(std::fs::read_to_string(&credential).map_err(|e| {
                        Error::ConnectionFailed(format!(
                            "credential {} not delivered: {e}",
                            credential.display()
                        ))
                    })?);
                let mut config = tokio_postgres::Config::new();
                config
                    .user(format!("{}_{}", app.replace('-', "_"), role.noun()))
                    .password(password.trim())
                    .dbname(app);
                let connection = endpoint
                    .connect(to.clone(), ALPN)
                    .await
                    .map_err(|e| failed(&format!("dialing the database member: {e}")))?;
                let (send, recv) = connection.open_bi().await.map_err(|e| failed(&e))?;
                // NoTls sends no SSLRequest (`can_connect` is false): the postgres
                // wire starts clean on the stream, encrypted by the mesh itself.
                let (client, driver) = config
                    .connect_raw(tokio::io::join(recv, send), tokio_postgres::NoTls)
                    .await
                    .map_err(|e| failed(&e))?;
                tokio::spawn(async move {
                    if let Err(e) = driver.await {
                        tracing::debug!(error = %e, "database connection ended");
                    }
                    // The QUIC connection closes when its last handle drops; it
                    // must outlive the driver, not the connect call.
                    drop(connection);
                });
                Ok(client)
            }
            Connector::Socket { dir, database } => {
                let mut config = tokio_postgres::Config::new();
                config
                    .host(dir.display().to_string())
                    .user("postgres")
                    .dbname(database)
                    .connect_timeout(std::time::Duration::from_secs(5));
                let (client, driver) = config
                    .connect(tokio_postgres::NoTls)
                    .await
                    .map_err(|e| failed(&e))?;
                tokio::spawn(async move {
                    if let Err(e) = driver.await {
                        tracing::debug!(error = %e, "database connection ended");
                    }
                });
                Ok(client)
            }
        }
    }
}

impl Host for State {}

/// Resolve a role-noun address against the app's grant and open the authenticated client —
/// the one place a location is reached; every open, sync and async, funnels through it.
/// Freestanding so the async funcs can clone the grant out of the store and dial off it.
async fn dial(
    grant: Option<Arc<super::Database>>,
    address: &str,
) -> Result<Arc<tokio_postgres::Client>, Error> {
    let requested = match address {
        "read" => Role::Read,
        "write" => Role::Write,
        other => {
            return Err(Error::ConnectionFailed(format!(
                "`{other}` is not a role: open takes \"read\" or \"write\" — the host owns locations"
            )));
        }
    };
    let Some(database) = grant else {
        return Err(Error::ConnectionFailed(
            "no database role is granted to this app".into(),
        ));
    };
    if requested != database.role {
        return Err(Error::ConnectionFailed(format!(
            "role `{}` is not granted — this app holds `{}`",
            requested.noun(),
            database.role.noun()
        )));
    }
    database.connector.connect(requested).await.map(Arc::new)
}

/// Prepare, bind, and run a read, materialising the columns and rows both `query` and
/// `query-async` hand back.
async fn fetch(
    client: &tokio_postgres::Client,
    statement: &str,
    params: &[ParameterValue],
) -> Result<(Vec<Column>, Vec<Row>), Error> {
    let prepared = client.prepare(statement).await.map_err(query_error)?;
    let params = to_sql_params(params)?;
    let refs: Vec<&(dyn ToSql + Sync)> = params
        .iter()
        .map(|p| p.as_ref() as &(dyn ToSql + Sync))
        .collect();
    let rows = client.query(&prepared, &refs).await.map_err(query_error)?;
    let columns = prepared
        .columns()
        .iter()
        .map(|c| Column {
            name: c.name().to_owned(),
            data_type: data_type(c.type_()),
        })
        .collect();
    let rows = rows.iter().map(to_row).collect::<Result<Vec<_>, Error>>()?;
    Ok((columns, rows))
}

/// Prepare, bind, and run a command, returning the affected-row count both `execute` and
/// `execute-async` hand back.
async fn run(
    client: &tokio_postgres::Client,
    statement: &str,
    params: &[ParameterValue],
) -> Result<u64, Error> {
    let prepared = client.prepare(statement).await.map_err(query_error)?;
    let params = to_sql_params(params)?;
    let refs: Vec<&(dyn ToSql + Sync)> = params
        .iter()
        .map(|p| p.as_ref() as &(dyn ToSql + Sync))
        .collect();
    client.execute(&prepared, &refs).await.map_err(query_error)
}

fn sql_effect(
    statement: String,
    params: &[ParameterValue],
    outcome: Result<SqlEffect, String>,
) -> Effect {
    Effect::Sql {
        statement,
        params: params.iter().map(render_param).collect(),
        outcome,
    }
}

impl HostConnectionTrait for State {
    /// `address` is a role noun — "read" or "write" — never a location. Refused unless it
    /// names exactly the granted role.
    async fn open(&mut self, address: String) -> Result<Resource<HostConnection>, Error> {
        let client = dial(self.database.clone(), &address).await?;
        Ok(self
            .table
            .push(HostConnection { client })
            .expect("resource table push"))
    }

    async fn query(
        &mut self,
        this: Resource<HostConnection>,
        statement: String,
        params: Vec<ParameterValue>,
    ) -> Result<RowSet, Error> {
        let client = self
            .table
            .get(&this)
            .expect("connection handle")
            .client
            .clone();
        let result = fetch(&client, &statement, &params).await;
        self.sink.record(sql_effect(
            statement,
            &params,
            match &result {
                Ok((_, rows)) => Ok(SqlEffect::Rows(rows.len())),
                Err(e) => Err(render_error(e)),
            },
        ));
        result.map(|(columns, rows)| RowSet { columns, rows })
    }

    async fn execute(
        &mut self,
        this: Resource<HostConnection>,
        statement: String,
        params: Vec<ParameterValue>,
    ) -> Result<u64, Error> {
        let client = self
            .table
            .get(&this)
            .expect("connection handle")
            .client
            .clone();
        let result = run(&client, &statement, &params).await;
        self.sink.record(sql_effect(
            statement,
            &params,
            match &result {
                Ok(affected) => Ok(SqlEffect::Affected(*affected)),
                Err(e) => Err(render_error(e)),
            },
        ));
        result
    }

    async fn drop(&mut self, this: Resource<HostConnection>) -> wasmtime::Result<()> {
        self.table.delete(this)?;
        Ok(())
    }
}

/// The 0.3 half of the surface: `async func`s bind to static methods over an `Accessor` —
/// the store reached re-entrantly, never held across an await — so the host dials and runs
/// SQL off the store while the guest task stays suspended, then hands back host-fed
/// `stream<row>`/`future` ends. Every path records to the tape exactly as its sync twin does.
impl HostConnectionWithStore<State> for HasSelf<State> {
    async fn open_async(
        accessor: &Accessor<State, Self>,
        address: String,
    ) -> Result<Resource<HostConnection>, Error> {
        let grant = accessor.with(|mut a| a.get().database.clone());
        let client = dial(grant, &address).await?;
        Ok(accessor.with(|mut a| {
            a.get()
                .table
                .push(HostConnection { client })
                .expect("resource table push")
        }))
    }

    async fn query_async(
        accessor: &Accessor<State, Self>,
        this: Resource<HostConnection>,
        statement: String,
        params: Vec<ParameterValue>,
    ) -> Result<
        (
            Vec<Column>,
            StreamReader<Row>,
            FutureReader<Result<(), Error>>,
        ),
        Error,
    > {
        let client = accessor.with(|mut a| {
            a.get()
                .table
                .get(&this)
                .expect("connection handle")
                .client
                .clone()
        });
        let result = fetch(&client, &statement, &params).await;
        accessor.with(|mut a| {
            a.get().sink.record(sql_effect(
                statement,
                &params,
                match &result {
                    Ok((_, rows)) => Ok(SqlEffect::Rows(rows.len())),
                    Err(e) => Err(render_error(e)),
                },
            ));
            let (columns, rows) = result?;
            let stream = StreamReader::new(&mut a, rows).map_err(other)?;
            let done = FutureReader::new(
                &mut a,
                std::future::ready(Ok::<_, std::convert::Infallible>(Ok(()))),
            )
            .map_err(other)?;
            Ok((columns, stream, done))
        })
    }

    async fn execute_async(
        accessor: &Accessor<State, Self>,
        this: Resource<HostConnection>,
        statement: String,
        params: Vec<ParameterValue>,
    ) -> Result<u64, Error> {
        let client = accessor.with(|mut a| {
            a.get()
                .table
                .get(&this)
                .expect("connection handle")
                .client
                .clone()
        });
        let result = run(&client, &statement, &params).await;
        accessor.with(|mut a| {
            a.get().sink.record(sql_effect(
                statement,
                &params,
                match &result {
                    Ok(affected) => Ok(SqlEffect::Affected(*affected)),
                    Err(e) => Err(render_error(e)),
                },
            ));
        });
        result
    }
}

fn other(e: impl std::fmt::Display) -> Error {
    Error::Other(e.to_string())
}

fn query_error(e: tokio_postgres::Error) -> Error {
    match e.as_db_error() {
        Some(db) => Error::QueryFailed(QueryError::DbError(DbError {
            as_text: db.to_string(),
            severity: db.severity().to_owned(),
            code: db.code().code().to_owned(),
            message: db.message().to_owned(),
            detail: db.detail().map(str::to_owned),
            extras: Vec::new(),
        })),
        None => Error::QueryFailed(QueryError::Text(e.to_string())),
    }
}

/// SQL NULL for any column type; parameter-value's db-null carries none.
#[derive(Debug)]
struct Null;

impl ToSql for Null {
    fn to_sql(
        &self,
        _: &Type,
        _: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        Ok(IsNull::Yes)
    }
    fn accepts(_: &Type) -> bool {
        true
    }
    to_sql_checked!();
}

/// The v1 parameter surface: the scalar types a projection needs. The rest of the variant
/// space (dates, ranges, arrays, decimals) waits for an app that needs it.
fn to_sql_params(params: &[ParameterValue]) -> Result<Vec<Box<dyn ToSql + Sync + Send>>, Error> {
    params
        .iter()
        .map(|p| -> Result<Box<dyn ToSql + Sync + Send>, Error> {
            Ok(match p {
                ParameterValue::Boolean(v) => Box::new(*v),
                ParameterValue::Int16(v) => Box::new(*v),
                ParameterValue::Int32(v) => Box::new(*v),
                ParameterValue::Int64(v) => Box::new(*v),
                ParameterValue::Floating32(v) => Box::new(*v),
                ParameterValue::Floating64(v) => Box::new(*v),
                ParameterValue::Str(v) => Box::new(v.clone()),
                ParameterValue::Binary(v) => Box::new(v.clone()),
                ParameterValue::DbNull => Box::new(Null),
                unsupported => {
                    return Err(Error::BadParameter(format!(
                        "parameter type not carried by the v1 host: {unsupported:?}"
                    )));
                }
            })
        })
        .collect()
}

fn data_type(ty: &Type) -> DbDataType {
    match *ty {
        Type::BOOL => DbDataType::Boolean,
        Type::INT2 => DbDataType::Int16,
        Type::INT4 => DbDataType::Int32,
        Type::INT8 => DbDataType::Int64,
        Type::FLOAT4 => DbDataType::Floating32,
        Type::FLOAT8 => DbDataType::Floating64,
        Type::TEXT | Type::VARCHAR | Type::BPCHAR => DbDataType::Str,
        Type::BYTEA => DbDataType::Binary,
        ref other => DbDataType::Other(other.to_string()),
    }
}

fn to_row(row: &tokio_postgres::Row) -> Result<Vec<DbValue>, Error> {
    row.columns()
        .iter()
        .enumerate()
        .map(|(i, column)| to_value(row, i, column.type_(), column.name()))
        .collect()
}

fn to_value(row: &tokio_postgres::Row, i: usize, ty: &Type, name: &str) -> Result<DbValue, Error> {
    fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
        row: &'a tokio_postgres::Row,
        i: usize,
        name: &str,
    ) -> Result<Option<T>, Error> {
        row.try_get(i)
            .map_err(|e| Error::ValueConversionFailed(format!("column `{name}`: {e}")))
    }
    let value = match *ty {
        Type::BOOL => get::<bool>(row, i, name)?.map(DbValue::Boolean),
        Type::INT2 => get::<i16>(row, i, name)?.map(DbValue::Int16),
        Type::INT4 => get::<i32>(row, i, name)?.map(DbValue::Int32),
        Type::INT8 => get::<i64>(row, i, name)?.map(DbValue::Int64),
        Type::FLOAT4 => get::<f32>(row, i, name)?.map(DbValue::Floating32),
        Type::FLOAT8 => get::<f64>(row, i, name)?.map(DbValue::Floating64),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR => get::<String>(row, i, name)?.map(DbValue::Str),
        Type::BYTEA => get::<Vec<u8>>(row, i, name)?.map(DbValue::Binary),
        ref other => {
            return Err(Error::ValueConversionFailed(format!(
                "column `{name}`: type `{other}` not carried by the v1 host"
            )));
        }
    };
    Ok(value.unwrap_or(DbValue::DbNull))
}

fn render_param(p: &ParameterValue) -> String {
    match p {
        ParameterValue::Boolean(v) => v.to_string(),
        ParameterValue::Int16(v) => v.to_string(),
        ParameterValue::Int32(v) => v.to_string(),
        ParameterValue::Int64(v) => v.to_string(),
        ParameterValue::Floating32(v) => v.to_string(),
        ParameterValue::Floating64(v) => v.to_string(),
        ParameterValue::Str(v) => format!("{v:?}"),
        ParameterValue::Binary(v) => format!("0x{}", hex::encode(v)),
        ParameterValue::DbNull => "null".to_owned(),
        other => format!("{other:?}"),
    }
}

/// One line per value, shared by the transcript's table dump.
pub fn render_value(v: &DbValue) -> String {
    match v {
        DbValue::Boolean(x) => x.to_string(),
        DbValue::Int16(x) => x.to_string(),
        DbValue::Int32(x) => x.to_string(),
        DbValue::Int64(x) => x.to_string(),
        DbValue::Floating32(x) => x.to_string(),
        DbValue::Floating64(x) => x.to_string(),
        DbValue::Str(x) => format!("{x:?}"),
        DbValue::Binary(x) => format!("0x{}", hex::encode(x)),
        DbValue::DbNull => "null".to_owned(),
        other => format!("{other:?}"),
    }
}

/// One native row for the transcript's table dump, through the same value surface the door
/// carries.
pub(crate) fn render_row(row: &tokio_postgres::Row) -> anyhow::Result<String> {
    let cells = row
        .columns()
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let value = to_value(row, i, c.type_(), c.name())
                .map_err(|e| anyhow::anyhow!(render_error(&e)))?;
            Ok(format!("{}={}", c.name(), render_value(&value)))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(format!("({})", cells.join(", ")))
}

fn render_error(e: &Error) -> String {
    match e {
        Error::QueryFailed(QueryError::DbError(db)) => format!("{}: {}", db.code, db.message),
        Error::QueryFailed(QueryError::Text(t)) => t.clone(),
        Error::ConnectionFailed(t) | Error::BadParameter(t) | Error::ValueConversionFailed(t) => {
            t.clone()
        }
        Error::Other(t) => t.clone(),
    }
}
