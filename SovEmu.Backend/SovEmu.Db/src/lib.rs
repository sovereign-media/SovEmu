//! SovEmu's database: one SQLite file in WAL mode, opened and migrated here
//! ([`open`], `migrations/`), and the two ways of writing to it that every area shares
//! ([`write_tx`], [`write_in_background`]). Which area owns each table is [`OWNERS`]; only the
//! owner's crate runs SQL on it.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool, Transaction};

/// Why the database could not be opened.
#[derive(Debug)]
pub enum Error {
    /// The file could not be opened or created.
    Open(sqlx::Error),
    /// A migration failed.
    Migrate(sqlx::migrate::MigrateError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(e) => write!(f, "opening the database: {e}"),
            Self::Migrate(e) => write!(f, "migrating the database: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Open(e) => Some(e),
            Self::Migrate(e) => Some(e),
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Self::Open(e)
    }
}

impl From<sqlx::migrate::MigrateError> for Error {
    fn from(e: sqlx::migrate::MigrateError) -> Self {
        Self::Migrate(e)
    }
}

/// Which crate owns each table: only the owner runs SQL on it, and everything else asks the
/// owner (a test in `sovemu-server` reads every crate's SQL against this). A new table joins
/// it in the migration's change. A crate may also read the [`VIEWS`] others publish.
pub const OWNERS: &[(&str, &str)] = &[
    // Accounts and sign-in.
    ("users", "sovemu-identity"),
    ("auth_sessions", "sovemu-identity"),
    ("oauth_clients", "sovemu-identity"),
    ("oauth_authorization_codes", "sovemu-identity"),
    ("oauth_access_tokens", "sovemu-identity"),
    ("oauth_refresh_tokens", "sovemu-identity"),
    ("oauth_device_grants", "sovemu-identity"),
    ("oauth_revocation_barriers", "sovemu-identity"),
    ("sign_in_devices", "sovemu-identity"),
    ("sign_in_capabilities", "sovemu-identity"),
    // The library as players see it.
    ("games", "sovemu-catalog"),
    ("game_discs", "sovemu-catalog"),
    ("game_metadata", "sovemu-catalog"),
    ("game_media", "sovemu-catalog"),
    ("game_lookups", "sovemu-catalog"),
    ("game_patches", "sovemu-catalog"),
    ("patch_choices", "sovemu-catalog"),
    ("scan_skipped", "sovemu-catalog"),
    ("favourites", "sovemu-catalog"),
    ("collections", "sovemu-catalog"),
    ("collection_games", "sovemu-catalog"),
    ("play_history", "sovemu-catalog"),
    // Playing.
    ("play_sessions", "sovemu-play"),
    ("cheats", "sovemu-play"),
    ("controller_mappings", "sovemu-play"),
    ("controller_defaults", "sovemu-play"),
    ("display_filters", "sovemu-play"),
    ("device_decode_times", "sovemu-play"),
    // The server's own choices.
    ("server_settings", "sovemu-settings"),
    ("system_settings", "sovemu-settings"),
    ("system_run_ahead", "sovemu-settings"),
    ("core_options", "sovemu-settings"),
    // Running the server.
    ("job_runs", "sovemu-jobs"),
    ("activity", "sovemu-ops"),
    ("client_events", "sovemu-ops"),
    ("resource_samples", "sovemu-ops"),
];

/// Read-only views an owner publishes for the others to join against (`0006_shared_views.sql`),
/// with their owner: any crate may read them; nothing writes them.
pub const VIEWS: &[(&str, &str)] =
    &[("library_games", "sovemu-catalog"), ("sign_in_families", "sovemu-identity")];

/// Opens (creating if needed) the SQLite database in WAL mode and applies the migrations.
pub async fn open(path: &Path) -> Result<SqlitePool, Error> {
    let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new().max_connections(8).connect_with(options).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

/// Runs a write without waiting for it, for an observer: it is told in code that cannot wait,
/// and must not slow or fail what it observes. A write that fails is logged as `what`. Outside a
/// runtime (a synchronous test) there is nothing to write with, so nothing is written.
pub fn write_in_background(
    what: &'static str,
    write: impl std::future::Future<Output = sqlx::Result<()>> + Send + 'static,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    runtime.spawn(async move {
        if let Err(e) = write.await {
            tracing::warn!(error = %e, what, "a background write failed");
        }
    });
}

/// A transaction that writes. It takes the write lock as it begins (`BEGIN IMMEDIATE`), waiting
/// up to the busy timeout for it. A plain `BEGIN` takes it only at the first write, and if
/// another connection committed since this one first read, SQLite cannot upgrade the stale
/// snapshot and fails at once (`SQLITE_BUSY_SNAPSHOT`, "database is locked", code 517),
/// whatever the timeout: a rescan while a lookup writes, say.
pub async fn write_tx(pool: &SqlitePool) -> sqlx::Result<Transaction<'static, Sqlite>> {
    pool.begin_with("BEGIN IMMEDIATE").await
}

/// The time, in Unix seconds, as the tables keep times they compare against.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read-then-write transaction while another connection commits: `BEGIN` fails as it
    /// writes; `write_tx` waits its turn and succeeds.
    #[tokio::test]
    async fn a_write_transaction_does_not_fail_when_another_wrote_first() {
        let dir = std::env::temp_dir().join(format!("sovemu-db-tx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = open(&dir.join("t.db")).await.unwrap();
        sqlx::query("CREATE TABLE t (n INTEGER)").execute(&pool).await.unwrap();

        let race = |immediate: bool| {
            let pool = pool.clone();
            async move {
                let mut tx = if immediate { write_tx(&pool).await? } else { pool.begin().await? };
                // Read first (a deferred transaction now holds a snapshot) …
                let _: i64 =
                    sqlx::query_scalar("SELECT COUNT(*) FROM t").fetch_one(&mut *tx).await?;
                // … another connection commits meanwhile (it waits for us with IMMEDIATE) …
                let other = {
                    let pool = pool.clone();
                    tokio::spawn(async move {
                        sqlx::query("INSERT INTO t VALUES (1)").execute(&pool).await
                    })
                };
                tokio::time::sleep(Duration::from_millis(100)).await;
                // … then write.
                sqlx::query("INSERT INTO t VALUES (2)").execute(&mut *tx).await?;
                tx.commit().await?;
                other.await.expect("joins")?;
                sqlx::Result::Ok(())
            }
        };
        let deferred = race(false).await;
        assert!(
            deferred.as_ref().is_err_and(|e: &sqlx::Error| e.to_string().contains("locked")),
            "a plain BEGIN fails: {deferred:?}"
        );
        race(true).await.expect("BEGIN IMMEDIATE succeeds");
        pool.close().await;
        std::fs::remove_dir_all(dir).ok();
    }
}
