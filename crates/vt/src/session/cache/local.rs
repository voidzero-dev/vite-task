//! The local cache's folder, and the database in it.

use std::fs::File;

use once_cell::sync::OnceCell;
use rusqlite::Connection;
use tokio::sync::Mutex;
use vt_path::{AbsolutePath, AbsolutePathBuf};

#[derive(Debug)]
pub(super) struct Local {
    /// The database, opened by the first lookup or update (see [`Self::conn`]).
    /// While it's open, Windows can't delete a folder that holds it, such as
    /// `node_modules`, so tasks that don't use the cache must not open it.
    conn: OnceCell<Mutex<Connection>>,
    /// The folder that holds the database and the output archives.
    dir: AbsolutePathBuf,
}

impl Local {
    /// The database in `dir` is opened on first use.
    pub(super) const fn new(dir: AbsolutePathBuf) -> Self {
        Self { conn: OnceCell::new(), dir }
    }

    /// The folder that holds the database and the output archives.
    pub(super) fn dir(&self) -> &AbsolutePath {
        &self.dir
    }

    /// The database connection, opened on first use.
    pub(super) fn conn(&self) -> anyhow::Result<&Mutex<Connection>> {
        self.conn.get_or_try_init(|| {
            // A task that ran before the first use may have deleted the folder.
            std::fs::create_dir_all(&self.dir)?;

            // Use file lock to prevent race conditions when multiple processes initialize the database
            let lock_path = self.dir.join("db_open.lock");
            let lock_file = File::create(lock_path.as_path())?;
            lock_file.lock()?;

            let db_path = self.dir.join("cache.db");
            let conn = Connection::open(db_path.as_path())?;
            enable_wal(&conn)?;
            // The schema version is encoded in the directory name (see
            // `cache_schema_dir_name`), so any database in this directory already has
            // the current schema: there is nothing to migrate or version-check. Ensure
            // the tables exist in a single round-trip. On an existing database the
            // `IF NOT EXISTS` creates are near-free no-ops (a schema lookup, no write);
            // on a fresh one they create the tables. This runs once per process.
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS cache_entries (key BLOB PRIMARY KEY, value BLOB);
                 CREATE TABLE IF NOT EXISTS task_fingerprints (key BLOB PRIMARY KEY, value BLOB);",
            )?;
            // Lock is released when lock_file is dropped
            Ok(Mutex::new(conn))
        })
    }
}

/// Switches `conn` to WAL mode and, if that worked, sets `synchronous=NORMAL`.
///
/// With `NORMAL`, commits don't wait for a sync; SQLite syncs the WAL at checkpoints instead.
/// In WAL mode, a power loss can roll back the latest commits (their entries become cache
/// misses) but can't corrupt the database.
///
/// `PRAGMA journal_mode=WAL` doesn't return an error when SQLite can't use WAL. It keeps the
/// current mode, usually a rollback journal, and returns that mode's name. With a rollback
/// journal, `NORMAL` has a small chance of corrupting the database after a power loss, so
/// `synchronous` stays `FULL` unless the result is `wal`.
fn enable_wal(conn: &Connection) -> rusqlite::Result<()> {
    let is_wal = conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| {
        Ok(row.get_ref(0)?.as_str()?.eq_ignore_ascii_case("wal"))
    })?;
    if is_wal {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn temp_dir() -> (TempDir, AbsolutePathBuf) {
        let tmp = TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        (tmp, dir)
    }

    fn open_raw(db: &AbsolutePath) -> Connection {
        Connection::open(db.as_path()).unwrap()
    }

    /// Reopening the same cache directory keeps existing entries: the tables are
    /// created with `IF NOT EXISTS`, so a second open never wipes the database.
    #[test]
    fn reopening_preserves_existing_entries() {
        let (_tmp, dir) = temp_dir();

        Local::new(dir.clone()).conn().unwrap();
        {
            let conn = open_raw(&dir.join("cache.db"));
            conn.execute("INSERT INTO cache_entries (key, value) VALUES (X'01', X'02')", ())
                .unwrap();
        }

        // Reopening must not recreate or clear the tables.
        Local::new(dir.clone()).conn().unwrap();

        let count: u32 = open_raw(&dir.join("cache.db"))
            .query_one("SELECT COUNT(*) FROM cache_entries", (), |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    /// Regression test for vite-plus#1785: two different schema-version
    /// directories under the same cache base are fully independent, so caches
    /// from different Vite+ versions never collide (each version reads and
    /// writes only its own directory).
    #[test]
    fn version_directories_are_isolated() {
        let (_tmp, base) = temp_dir();

        let dir_a = base.join("v13");
        let dir_b = base.join("v14");

        Local::new(dir_a.clone()).conn().unwrap();
        Local::new(dir_b.clone()).conn().unwrap();

        assert!(dir_a.join("cache.db").as_path().exists());
        assert!(dir_b.join("cache.db").as_path().exists());

        // A row written into A is invisible to B.
        {
            let conn = open_raw(&dir_a.join("cache.db"));
            conn.execute("INSERT INTO cache_entries (key, value) VALUES (X'01', X'02')", ())
                .unwrap();
        }
        let count_b: u32 = open_raw(&dir_b.join("cache.db"))
            .query_one("SELECT COUNT(*) FROM cache_entries", (), |r| r.get(0))
            .unwrap();
        assert_eq!(count_b, 0);
    }

    /// `synchronous` is `NORMAL` only when the database is in WAL mode (see `enable_wal` for why).
    #[test]
    fn sync_is_relaxed_only_in_wal_mode() {
        let (_tmp, dir) = temp_dir();
        let local = Local::new(dir);
        let (mode, sync): (Box<str>, _) = {
            let conn = local.conn().unwrap().try_lock().unwrap();
            (
                conn.query_one("PRAGMA journal_mode", (), |r| r.get(0)).unwrap(),
                conn.query_one("PRAGMA synchronous", (), |r| r.get(0)).unwrap(),
            )
        };
        assert_eq!((&*mode, sync), ("wal", 1)); // 1 = NORMAL

        // An in-memory database can't use WAL: `journal_mode=WAL` leaves it in `memory` mode,
        // and `synchronous` keeps the SQLite default, FULL.
        let memory = Connection::open_in_memory().unwrap();
        enable_wal(&memory).unwrap();
        let mode: Box<str> = memory.query_one("PRAGMA journal_mode", (), |r| r.get(0)).unwrap();
        let sync = memory.query_one("PRAGMA synchronous", (), |r| r.get(0)).unwrap();
        assert_eq!((&*mode, sync), ("memory", 2)); // 2 = FULL
    }
}
