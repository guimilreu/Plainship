use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use sqlx::{
    ConnectOptions, Connection, SqlitePool,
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

/// Takes the conversations with the assistant out of a copy. They are encrypted,
/// so they do not compress, and nobody needs them to bring back a server.
pub async fn leave_out_conversations(file: &Path) -> sqlx::Result<()> {
    let mut db = file_options(file)
        .journal_mode(SqliteJournalMode::Delete)
        .connect()
        .await?;
    for query in [
        "DELETE FROM approvals",
        "DELETE FROM conversations",
        "VACUUM",
    ] {
        sqlx::query(query).execute(&mut db).await?;
    }
    db.close().await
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

#[cfg(test)]
mod tests {
    use sqlx::migrate::Migrator;

    use super::*;

    const FILLED: &str = "
        INSERT INTO users VALUES (1, 'ana@example.com', 'hash', 1);
        INSERT INTO apps (id, name, image, memory_mb, stopped, created_at, cpu_millis, port,
                          health_path, repo, branch, installation_id, root_dir, dockerfile,
                          auto_deploy, kind)
            VALUES (1, 'shop', '', 512, 1, 10, 500, 8080, '/health', 'ana/shop', 'main', 7,
                    'web', 'Dockerfile.prod', 0, 'app'),
                   (2, 'shop-db', 'postgres:18-alpine', 256, 0, 11, NULL, NULL,
                    NULL, NULL, NULL, NULL, '', NULL, 1, 'postgres'),
                   (9, 'gone', 'nginx', 64, 0, 12, NULL, NULL,
                    NULL, NULL, NULL, NULL, '', NULL, 1, 'app');
        DELETE FROM apps WHERE id = 9;
        INSERT INTO deploys (id, app_id, image, status, started_at)
            VALUES (3, 1, 'shop:3', 'succeeded', 20), (4, 2, 'postgres', 'active', 21);
        INSERT INTO env VALUES (1, 'KEY', x'00ff'), (2, 'POSTGRES_PASSWORD', x'01');
        INSERT INTO domains VALUES ('shop.example.com', 1), ('panel.example.com', NULL);
        INSERT INTO volumes VALUES ('data-1', 1, '/data', NULL, NULL),
                                   ('data-2', 2, '/var/lib/postgresql', 4, 30);
        INSERT INTO backup_schedules VALUES (2, 24, 180, 14, 1);
        INSERT INTO backups (id, app_id, scheduled, status, key, started_at)
            VALUES (5, 2, 1, 'succeeded', 'shop-db/a.postgres.sql.gz', 40);";
    const TABLES: [&str; 8] = [
        "users",
        "apps",
        "deploys",
        "env",
        "domains",
        "volumes",
        "backup_schedules",
        "backups",
    ];

    fn up_to(version: i64) -> Migrator {
        let mut migrator = sqlx::migrate!();
        migrator
            .migrations
            .to_mut()
            .retain(|m| m.version <= version);
        migrator
    }

    /// Every row of a table, with the columns in the order of their names.
    async fn rows(pool: &SqlitePool, table: &str) -> Vec<String> {
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info(?) ORDER BY name")
                .bind(table)
                .fetch_all(pool)
                .await
                .unwrap();
        let values: Vec<_> = columns.iter().map(|c| format!("quote({c})")).collect();
        let query = format!("SELECT concat_ws('|', {}) FROM {table}", values.join(", "));
        sqlx::query_scalar(sqlx::AssertSqlSafe(query))
            .fetch_all(pool)
            .await
            .unwrap()
    }

    async fn everything(pool: &SqlitePool) -> Vec<Vec<String>> {
        let mut all = Vec::new();
        for table in TABLES {
            all.push(rows(pool, table).await);
        }
        all
    }

    #[tokio::test]
    async fn new_kinds_of_databases_lose_no_data() {
        let pool = empty_pool().await;
        up_to(4).run(&pool).await.unwrap();
        sqlx::raw_sql(FILLED).execute(&pool).await.unwrap();
        let before = everything(&pool).await;
        assert!(before.iter().all(|rows| !rows.is_empty()));

        up_to(5).run(&pool).await.unwrap();
        assert_eq!(everything(&pool).await, before);

        // It also survives stopping right before it is written down.
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 5")
            .execute(&pool)
            .await
            .unwrap();
        up_to(5).run(&pool).await.unwrap();
        assert_eq!(everything(&pool).await, before);

        let on: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(on, 1);
        let broken = sqlx::query("PRAGMA foreign_key_check").fetch_all(&pool);
        assert!(broken.await.unwrap().is_empty());
        let sound: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(sound, "ok");

        // The last app had the number 9, and Docker may still have parts of it.
        let insert = "INSERT INTO apps (name, kind, image, memory_mb, created_at)
                      VALUES (?, ?, '', 512, 1) RETURNING id";
        for (id, kind) in [(10, "mysql"), (11, "mariadb"), (12, "mongodb")] {
            let new: i64 = sqlx::query_scalar(insert)
                .bind(kind)
                .bind(kind)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(new, id);
        }
        let unknown = sqlx::query(insert).bind("x").bind("oracle").execute(&pool);
        assert!(unknown.await.is_err());

        // The other tables follow the new one.
        sqlx::query("DELETE FROM apps WHERE id = 2")
            .execute(&pool)
            .await
            .unwrap();
        assert!(rows(&pool, "backups").await.is_empty());
        assert_eq!(rows(&pool, "deploys").await.len(), 1);
        let orphan = "INSERT INTO env VALUES (2, 'KEY', x'00')";
        assert!(sqlx::query(orphan).execute(&pool).await.is_err());
    }
}
