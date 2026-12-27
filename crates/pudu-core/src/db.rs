//! Cliente básico de base de datos: listar tablas y consultar, solo lectura por defecto.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::TryStreamExt;
use mysql_async::prelude::Queryable;
use percent_encoding::percent_decode_str;
use reqwest::Url;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::model::Target;
use crate::net::{self, Io, Link};
use crate::ssh::SshError;
use crate::tls;

/// Filas que se conservan de un resultado.
const ROWS: usize = 500;
/// Caracteres que se conservan de una celda.
const CELL: usize = 300;

#[derive(Default, Debug)]
pub struct Grid {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub note: String,
}

impl Grid {
    fn push(&mut self, row: impl FnOnce() -> Vec<String>) {
        if self.rows.len() < ROWS {
            self.rows.push(row());
        } else {
            self.note = format!("Se muestran las primeras {ROWS} filas");
        }
    }
}

fn cell(text: impl ToString) -> String {
    let text = text.to_string();
    match text.char_indices().nth(CELL) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn fail(error: impl std::fmt::Display) -> SshError {
    SshError::Command(error.to_string())
}

pub enum Db {
    Postgres(
        tokio_postgres::Client,
        Option<Box<dyn std::any::Any + Send>>,
    ),
    MySql(mysql_async::Conn, Option<net::Listener>),
    SqlServer(
        Box<tiberius::Client<Compat<Box<dyn Io>>>>,
        Option<Box<dyn std::any::Any + Send>>,
    ),
    Sqlite(String),
}

/// `postgres://`, `mysql://`, `sqlserver://` o `sqlite:ruta`.
pub fn is_address(address: &str) -> bool {
    if let Some(path) = address.strip_prefix("sqlite:") {
        return !path.is_empty();
    }
    Url::parse(address).is_ok_and(|url| {
        matches!(
            url.scheme(),
            "postgres" | "postgresql" | "mysql" | "mariadb" | "sqlserver"
        ) && url.host_str().is_some()
            // La contraseña va en su campo cifrado, no en la dirección visible.
            && url.password().is_none()
    })
}

struct Login {
    host: String,
    user: String,
    password: String,
    database: Option<String>,
    encrypt: bool,
}

/// `route` trae los saltos y el destino con usuario y contraseña; host y puerto salen de la URL.
pub async fn connect(
    address: &str,
    mut route: Vec<Target>,
    password: String,
    known: &BTreeMap<String, String>,
) -> Result<Db, SshError> {
    if let Some(path) = address.strip_prefix("sqlite:") {
        if !std::path::Path::new(path).is_file() {
            return Err(fail(format!("No existe el archivo {path}")));
        }
        return Ok(Db::Sqlite(path.to_string()));
    }
    if !is_address(address) {
        return Err(fail("Dirección de base de datos no válida"));
    }
    let url = Url::parse(address).map_err(fail)?;
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = url.port().unwrap_or(match url.scheme() {
        "mysql" | "mariadb" => 3306,
        "sqlserver" => 1433,
        _ => 5432,
    });
    let Some(target) = route.last_mut() else {
        return Err(fail("Falta el destino"));
    };
    (target.host, target.port) = (host.clone(), port);
    let decode = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
    let user = match url.username() {
        "" => target.user.clone(),
        user => decode(user),
    };
    let tunneled = route.len() > 1;
    let local = matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1");
    let login = Login {
        // Dentro del túnel SSH o en el propio equipo ya no viaja por la red.
        encrypt: !tunneled && !local && url.query() != Some("sslmode=disable"),
        database: Some(decode(url.path().trim_start_matches('/'))).filter(|d| !d.is_empty()),
        host,
        user,
        password,
    };
    let pinned = known.get(&format!("tls:{}:{port}", login.host)).cloned();
    let link = net::open(&route, known).await?;
    match url.scheme() {
        "mysql" | "mariadb" => mysql(link, login, tunneled, port).await,
        "sqlserver" => sql_server(link, login, port).await,
        _ => postgres(link, login, port, pinned).await,
    }
}

async fn postgres(
    link: Link,
    login: Login,
    port: u16,
    pinned: Option<String>,
) -> Result<Db, SshError> {
    use tokio_postgres::config::SslMode;
    use tokio_postgres::tls::MakeTlsConnect;

    let mut config = tokio_postgres::Config::new();
    config
        .host(&login.host)
        .port(port)
        .user(&login.user)
        .password(&login.password)
        .ssl_mode(if login.encrypt {
            SslMode::Require
        } else {
            SslMode::Disable
        });
    if let Some(database) = &login.database {
        config.dbname(database);
    }
    let rejected = tls::Rejected::default();
    let tls_config = tls::config(&format!("{}:{port}", login.host), pinned, rejected.clone())?;
    let mut make = tokio_postgres_rustls::MakeRustlsConnect::new(tls_config);
    let connector =
        <tokio_postgres_rustls::MakeRustlsConnect as MakeTlsConnect<Box<dyn Io>>>::make_tls_connect(
            &mut make,
            &login.host,
        )
        .map_err(fail)?;
    let Link { stream, _hops } = link;
    let (client, connection) = config
        .connect_raw(stream, connector)
        .await
        .map_err(|e| tls::reason(&rejected, describe(&e)))?;
    // Termina sola cuando se suelta el cliente.
    tokio::spawn(connection);
    Ok(Db::Postgres(client, Some(Box::new(_hops))))
}

/// El error de tokio-postgres no dice nada sin su causa.
fn describe(error: &tokio_postgres::Error) -> String {
    match error.as_db_error() {
        Some(db) => db.to_string(),
        None => std::error::Error::source(error)
            .map_or_else(|| error.to_string(), |cause| format!("{error}: {cause}")),
    }
}

async fn mysql(link: Link, login: Login, tunneled: bool, port: u16) -> Result<Db, SshError> {
    let mut options = mysql_async::OptsBuilder::default()
        .user(Some(login.user))
        .pass(Some(login.password))
        .db_name(login.database)
        .prefer_socket(false);
    // mysql_async abre su propio TCP: por un salto SSH necesita un puerto local.
    let listener = if tunneled {
        let listener = net::relay(link).await?;
        options = options.ip_or_hostname("127.0.0.1").tcp_port(listener.port);
        Some(listener)
    } else {
        options = options.ip_or_hostname(login.host).tcp_port(port);
        None
    };
    if login.encrypt {
        options = options.ssl_opts(mysql_async::SslOpts::default());
    }
    tls::init();
    let connection = mysql_async::Conn::new(options).await.map_err(fail)?;
    Ok(Db::MySql(connection, listener))
}

async fn sql_server(link: Link, login: Login, port: u16) -> Result<Db, SshError> {
    let mut config = tiberius::Config::new();
    config.host(&login.host);
    config.port(port);
    config.authentication(tiberius::AuthMethod::sql_server(
        &login.user,
        &login.password,
    ));
    if let Some(database) = &login.database {
        config.database(database);
    }
    config.encryption(if login.encrypt {
        tiberius::EncryptionLevel::Required
    } else {
        // Las credenciales se cifran igualmente; el certificado local suele ser autofirmado.
        tiberius::EncryptionLevel::Off
    });
    if !login.encrypt {
        config.trust_cert();
    }
    tls::init();
    let Link { stream, _hops } = link;
    let client = tiberius::Client::connect(config, stream.compat_write())
        .await
        .map_err(fail)?;
    Ok(Db::SqlServer(Box::new(client), Some(Box::new(_hops))))
}

/// SQL Server no tiene sesión de solo lectura: se admite solo una consulta sin palabras que escriban.
fn reads_only(sql: &str) -> bool {
    const WRITES: [&str; 20] = [
        "alter", "backup", "bulk", "commit", "create", "deny", "delete", "drop", "exec", "execute",
        "grant", "insert", "into", "merge", "restore", "revoke", "rollback", "shutdown",
        "truncate", "update",
    ];
    let lower = sql.to_ascii_lowercase();
    let mut words = lower
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty());
    matches!(words.next(), Some("select" | "with")) && words.all(|w| !WRITES.contains(&w))
}

fn sql_value(data: &tiberius::ColumnData<'static>) -> String {
    use tiberius::{ColumnData as C, FromSql};
    fn show<T: ToString>(value: &Option<T>) -> String {
        value.as_ref().map_or("NULL".into(), ToString::to_string)
    }
    match data {
        C::U8(v) => show(v),
        C::I16(v) => show(v),
        C::I32(v) => show(v),
        C::I64(v) => show(v),
        C::F32(v) => show(v),
        C::F64(v) => show(v),
        C::Bit(v) => show(v),
        C::String(v) => show(v),
        C::Guid(v) => show(v),
        C::Numeric(v) => show(v),
        C::Binary(v) => show(&v.as_ref().map(|b| format!("<{} bytes>", b.len()))),
        C::Xml(v) => show(v),
        C::DateTime(_) | C::SmallDateTime(_) | C::DateTime2(_) => {
            show(&chrono::NaiveDateTime::from_sql(data).ok().flatten())
        }
        C::Date(_) => show(&chrono::NaiveDate::from_sql(data).ok().flatten()),
        C::Time(_) => show(&chrono::NaiveTime::from_sql(data).ok().flatten()),
        C::DateTimeOffset(_) => show(
            &chrono::DateTime::<chrono::FixedOffset>::from_sql(data)
                .ok()
                .flatten(),
        ),
        #[allow(unreachable_patterns)]
        other => format!("{other:?}"),
    }
}

fn mysql_value(value: mysql_async::Value) -> String {
    use mysql_async::Value as V;
    match value {
        V::NULL => "NULL".into(),
        V::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        other => other.as_sql(false).trim_matches('\'').to_string(),
    }
}

fn sqlite_query(path: &str, sql: &str, write: bool) -> Result<Grid, SshError> {
    use rusqlite::OpenFlags;
    use rusqlite::types::ValueRef;
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let connection = rusqlite::Connection::open_with_flags(path, mode).map_err(fail)?;
    let mut statement = connection.prepare(sql).map_err(fail)?;
    let mut grid = Grid {
        columns: statement.column_names().map(String::from).collect(),
        ..Grid::default()
    };
    if grid.columns.is_empty() {
        let changed = statement.execute([]).map_err(fail)?;
        grid.note = format!("{changed} filas afectadas");
        return Ok(grid);
    }
    let count = grid.columns.len();
    let mut rows = statement.query([]).map_err(fail)?;
    while let Some(row) = rows.next().map_err(fail)? {
        if grid.rows.len() == ROWS {
            grid.note = format!("Se muestran las primeras {ROWS} filas");
            break;
        }
        let values = (0..count)
            .map(|i| {
                Ok(cell(match row.get_ref(i)? {
                    ValueRef::Null => "NULL".into(),
                    ValueRef::Integer(v) => v.to_string(),
                    ValueRef::Real(v) => v.to_string(),
                    ValueRef::Text(v) => String::from_utf8_lossy(v).into_owned(),
                    ValueRef::Blob(v) => format!("<{} bytes>", v.len()),
                }))
            })
            .collect::<Result<_, rusqlite::Error>>()
            .map_err(fail)?;
        grid.rows.push(values);
    }
    Ok(grid)
}

impl Db {
    pub async fn tables(&mut self) -> Result<Vec<String>, SshError> {
        let sql = match self {
            Db::Postgres(..) => {
                "SELECT table_schema || '.' || table_name FROM information_schema.tables \
                 WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY 1"
            }
            Db::MySql(..) => {
                "SELECT CONCAT(table_schema, '.', table_name) FROM information_schema.tables \
                 WHERE table_schema NOT IN \
                 ('mysql', 'information_schema', 'performance_schema', 'sys') ORDER BY 1"
            }
            Db::SqlServer(..) => {
                "SELECT table_schema + '.' + table_name FROM information_schema.tables ORDER BY 1"
            }
            Db::Sqlite(_) => {
                "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') ORDER BY 1"
            }
        };
        let grid = self.query(sql, false).await?;
        Ok(grid.rows.into_iter().flatten().collect())
    }

    /// Consulta que muestra las primeras filas de una tabla devuelta por `tables`.
    pub fn preview(&self, table: &str) -> String {
        let quoted = |open: char, close: char| {
            table
                .splitn(2, '.')
                .map(|part| {
                    let escaped = part.replace(close, &format!("{close}{close}"));
                    format!("{open}{escaped}{close}")
                })
                .collect::<Vec<_>>()
                .join(".")
        };
        match self {
            Db::Postgres(..) => format!("SELECT * FROM {} LIMIT 100", quoted('"', '"')),
            Db::MySql(..) => format!("SELECT * FROM {} LIMIT 100", quoted('`', '`')),
            Db::SqlServer(..) => format!("SELECT TOP 100 * FROM {}", quoted('[', ']')),
            Db::Sqlite(_) => {
                format!("SELECT * FROM \"{}\" LIMIT 100", table.replace('"', "\"\""))
            }
        }
    }

    /// Sin `write`, el servidor (o el archivo) rechaza cualquier cambio.
    pub async fn query(&mut self, sql: &str, write: bool) -> Result<Grid, SshError> {
        let mut grid = Grid::default();
        match self {
            Db::Postgres(client, _) => {
                let pg = |e| fail(describe(&e));
                if !write {
                    // Preparar falla si hay más de una sentencia (no puede colarse un COMMIT).
                    client.prepare(sql).await.map_err(pg)?;
                    client.batch_execute("BEGIN READ ONLY").await.map_err(pg)?;
                }
                let result = client.simple_query(sql).await;
                if !write {
                    client.batch_execute("ROLLBACK").await.map_err(pg)?;
                }
                for message in result.map_err(pg)? {
                    use tokio_postgres::SimpleQueryMessage as M;
                    match message {
                        M::RowDescription(columns) => {
                            grid.columns = columns.iter().map(|c| c.name().into()).collect();
                        }
                        M::Row(row) => grid.push(|| {
                            (0..row.len())
                                .map(|i| cell(row.get(i).unwrap_or("NULL")))
                                .collect()
                        }),
                        M::CommandComplete(n) if grid.columns.is_empty() => {
                            grid.note = format!("{n} filas afectadas");
                        }
                        _ => {}
                    }
                }
            }
            Db::MySql(connection, _) => {
                // Se repite cada vez: una consulta anterior pudo cambiarlo.
                let mode = if write { "READ WRITE" } else { "READ ONLY" };
                connection
                    .query_drop(format!("SET SESSION TRANSACTION {mode}"))
                    .await
                    .map_err(fail)?;
                // La versión preparada admite una sola sentencia.
                let mut result = connection.exec_iter(sql, ()).await.map_err(fail)?;
                grid.columns = result
                    .columns_ref()
                    .iter()
                    .map(|c| c.name_str().into_owned())
                    .collect();
                while let Some(row) = result.next().await.map_err(fail)? {
                    grid.push(|| {
                        row.unwrap()
                            .into_iter()
                            .map(|v| cell(mysql_value(v)))
                            .collect()
                    });
                }
                if grid.columns.is_empty() {
                    grid.note = format!("{} filas afectadas", result.affected_rows());
                }
                result.drop_result().await.map_err(fail)?;
            }
            Db::SqlServer(client, _) => {
                if !write && !reads_only(sql) {
                    return Err(fail("En solo lectura se admite una consulta SELECT o WITH"));
                }
                let batch = if write {
                    sql.to_string()
                } else {
                    format!("BEGIN TRANSACTION;\n{sql}\n;ROLLBACK TRANSACTION")
                };
                let mut stream = client.simple_query(batch).await.map_err(fail)?;
                while let Some(item) = stream.try_next().await.map_err(fail)? {
                    match item {
                        tiberius::QueryItem::Metadata(meta) => {
                            grid.columns = meta.columns().iter().map(|c| c.name().into()).collect();
                        }
                        tiberius::QueryItem::Row(row) => {
                            grid.push(|| row.into_iter().map(|v| cell(sql_value(&v))).collect())
                        }
                    }
                }
            }
            Db::Sqlite(path) => {
                let (path, sql) = (path.clone(), sql.to_string());
                return tokio::task::spawn_blocking(move || sqlite_query(&path, &sql, write))
                    .await
                    .map_err(fail)?;
            }
        }
        Ok(grid)
    }
}

/// Para compartir una conexión entre consultas lanzadas desde la interfaz.
pub type Shared = Arc<tokio::sync::Mutex<Db>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_guard_and_addresses() {
        assert!(reads_only("SELECT updated_at FROM t"));
        assert!(reads_only(" with a as (select 1) select * from a"));
        for bad in [
            "DELETE FROM t",
            "select 1; drop table t",
            "select 1 commit delete from t",
            "select * into copia from t",
            "exec sp_who",
        ] {
            assert!(!reads_only(bad), "{bad}");
        }
        assert!(is_address("postgres://u@db:5432/app"));
        assert!(is_address("sqlite:C:/datos/a.db"));
        for bad in [
            "db:5432",
            "postgres://u:clave@db/app",
            "http://db",
            "sqlite:",
        ] {
            assert!(!is_address(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn sqlite_is_read_only_by_default() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE \"a b\"(x); INSERT INTO \"a b\" VALUES (7)")
            .unwrap();
        let address = format!("sqlite:{}", path.display());
        let mut db = connect(&address, Vec::new(), String::new(), &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(db.tables().await.unwrap(), ["a b"]);
        let preview = db.preview("a b");
        assert_eq!(db.query(&preview, false).await.unwrap().rows, [["7"]]);
        assert!(db.query("DELETE FROM \"a b\"", false).await.is_err());
        assert!(db.query("select 1; select 2", false).await.is_err());
        let changed = db.query("DELETE FROM \"a b\"", true).await.unwrap();
        assert_eq!(changed.note, "1 filas afectadas");
    }
}
