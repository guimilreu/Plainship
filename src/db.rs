use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use sqlx::{
    SqlitePool,
    sqlite::{
        SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions,
        SqliteSynchronous,
    },
};

pub const FILE: &str = "plainship.db";

/// Opens the database in `dir`, creating both when they do not exist.
pub async fn open(dir: &Path) -> io::Result<SqlitePool> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // The directory may have existed already, with wider permissions.
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;

    // What it says must still be true after a power failure. A deploy that it
    // forgot, for example, would leave data that nobody knows about.
    let options = options(dir, FILE).synchronous(SqliteSynchronous::Full);
    let pool = connect(options, 4).await?;
    migrate(&pool).await?;
    Ok(pool)
}

/// Opens the usage and state history. It is apart from the rest so that its
/// size and its work do not get in the way of what matters more.
pub async fn open_metrics(dir: &Path) -> io::Result<SqlitePool> {
    let pool = connect(options(dir, "metrics.db"), 2).await?;
    migrate_metrics(&pool).await?;
    Ok(pool)
}

pub async fn open_logs(dir: &Path) -> io::Result<SqlitePool> {
    let pool = connect(options(dir, "logs.db"), 2).await?;
    migrate_logs(&pool).await?;
    Ok(pool)
}

fn options(dir: &Path, file: &str) -> SqliteConnectOptions {
    file_options(&dir.join(file)).create_if_missing(true)
}

fn file_options(file: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(file)
        // Lets the file shrink after something is deleted.
        .auto_vacuum(SqliteAutoVacuum::Incremental)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
}

async fn connect(options: SqliteConnectOptions, connections: u32) -> io::Result<SqlitePool> {
    SqlitePoolOptions::new()
        .max_connections(connections)
        .connect_with(options)
        .await
        .map_err(io::Error::other)
}

// An upgrade does not copy the usage and the logs, which are large. So their
// structure can only grow, and an earlier version ignores what it does not know.

async fn migrate_metrics(pool: &SqlitePool) -> io::Result<()> {
    let mut migrator = sqlx::migrate!("migrations/metrics");
    migrator
        .set_ignore_missing(true)
        .run(pool)
        .await
        .map_err(io::Error::other)
}

async fn migrate_logs(pool: &SqlitePool) -> io::Result<()> {
    let mut migrator = sqlx::migrate!("migrations/logs");
    migrator
        .set_ignore_missing(true)
        .run(pool)
        .await
        .map_err(io::Error::other)
}

async fn migrate(pool: &SqlitePool) -> io::Result<()> {
    sqlx::migrate!().run(pool).await.map_err(io::Error::other)
}

/// The last change to the structure that this version knows.
pub fn latest() -> i64 {
    let migrations = sqlx::migrate!();
    migrations.iter().map(|m| m.version).max().unwrap_or(0)
}

pub fn remove(file: &Path) -> io::Result<()> {
    match fs::remove_file(file) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// The last change to its structure, which says which versions can read it.
pub async fn version(file: &Path) -> io::Result<i64> {
    let pool = connect(file_options(file), 1).await?;
    let version = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .map_err(io::Error::other);
    pool.close().await;
    version
}

/// Copies a database that nobody is using, with what is still in its log.
pub async fn copy(file: &Path, to: &Path) -> io::Result<()> {
    let pool = connect(file_options(file), 1).await?;
    let copied = sqlx::query("VACUUM INTO ?")
        .bind(to.to_str())
        .execute(&pool)
        .await
        .map_err(io::Error::other);
    pool.close().await;
    copied.map(|_| ())
}

/// Returns the stored value, or stores and returns the one given.
pub async fn setting_or(pool: &SqlitePool, key: &str, value: &str) -> sqlx::Result<String> {
    sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO NOTHING")
        .bind(key)
        .bind(value)
        .execute(pool)
        .await?;
    sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_one(pool)
        .await
}

/// Seconds since the Unix epoch, the only time format the database stores.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

#[cfg(test)]
pub async fn test_pool() -> SqlitePool {
    let pool = empty_pool().await;
    migrate(&pool).await.unwrap();
    pool
}

#[cfg(test)]
pub async fn test_store(kind: &str) -> SqlitePool {
    let pool = empty_pool().await;
    match kind {
        "metrics" => migrate_metrics(&pool).await.unwrap(),
        "logs" => migrate_logs(&pool).await.unwrap(),
        _ => panic!("there is no {kind} store"),
    }
    pool
}

#[cfg(test)]
async fn empty_pool() -> SqlitePool {
    // Each in-memory connection is its own database, so there must be only one.
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .in_memory(true)
                .foreign_keys(true),
        )
        .await
        .unwrap()
}
