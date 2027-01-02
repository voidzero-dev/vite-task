//! The local cache: a folder with a database of entries and their output
//! archives.

use std::fs::File;

use once_cell::sync::OnceCell;
use rusqlite::{Connection, Row, TransactionBehavior};
use rustc_hash::FxHashSet;
use tokio::sync::Mutex;
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
use vt_str::Str;

use super::{
    CacheEntry, CacheHit, CacheHitSource, CacheMiss,
    entries::decode_value,
    validation::{EntryMiss, MissReason, Validation},
};

/// How many records a key keeps.
const RECORDS_PER_KEY: u32 = 8;

/// An entry in the database.
#[derive(Debug)]
pub(super) struct Record {
    id: i64,
    /// The encoded [`CacheEntry`], so that it can be decoded off the
    /// scheduler's thread.
    value: Vec<u8>,
    /// The file name of its output archive, if it has one.
    archive: Option<Str>,
}

/// What looking for a hit in a task's records found.
#[derive(Debug)]
pub(super) enum Lookup {
    /// The record `id` is a hit, once its output archive `archive` is open.
    Hit {
        id: i64,
        hit: CacheHit,
        archive: Option<Str>,
    },
    Miss(CacheMiss),
    /// An entry is valid, but restoring it could leave files of newer runs next
    /// to its own, so the task must run. The miss says how a newer run differs.
    Leftovers(CacheMiss),
}

/// Look for a hit in `records`, which [`Local::records`] returned.
///
/// A hit unpacks its archive over the worktree and removes nothing. Each newer
/// run of the task with the same config may have written files since the entry
/// was last current, so a valid entry is a hit only if its output files include
/// theirs, and restoring it overwrites them all. Otherwise, a file such as
/// `dist/index-<hash>.js` would stay behind, or an output that the entry's run
/// left alone, because it was up to date then, would keep newer content. If a
/// newer run deleted such an output, that isn't noticed, and the output stays
/// missing.
///
/// Newer runs with another config don't count, so their files can stay behind.
/// If they did, switching between two values of an env would run a task whose
/// output names have a hash every time, instead of hitting. Runs of other
/// tasks that write to the same folder don't count either, even with the same
/// command.
pub(super) fn resolve(records: Vec<Record>, validation: &Validation) -> Lookup {
    let mut reason = MissReason::default();
    let mut newer_outputs: FxHashSet<RelativePathBuf> = FxHashSet::default();
    for Record { id, value, archive } in records {
        let entry: CacheEntry = match decode_value(&value) {
            Ok(entry) => entry,
            Err(err) => {
                // Its outputs aren't known, so replaying an older entry could
                // leave them behind.
                tracing::debug!(?err, "stopped at a local cache entry that doesn't decode");
                break;
            }
        };
        let outputs = entry.value.outputs.as_deref().unwrap_or_default();
        if let Err(miss) = validation.check(&entry, reason.file_check(validation)) {
            if matches!(miss, EntryMiss::Invalid(_)) {
                newer_outputs.extend(outputs.iter().cloned());
            }
            reason.add(miss);
            continue;
        }
        if newer_outputs.iter().all(|path| outputs.binary_search(path).is_ok()) {
            let baseline = Validation::describe(&entry, validation.file_check);
            let source = CacheHitSource::Local;
            let hit = CacheHit { entry: Box::new(entry), archive: None, source, baseline };
            return Lookup::Hit { id, hit, archive };
        }
        return Lookup::Leftovers(reason.into_miss());
    }
    Lookup::Miss(reason.into_miss())
}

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
            // the table exists in a single round-trip. On an existing database the
            // `IF NOT EXISTS` creates are near-free no-ops (a schema lookup, no write);
            // on a fresh one they create the table. This runs once per process.
            //
            // `value` is last because it can be large, and SQLite reads through it to reach
            // the columns after it.
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS records (
                     id INTEGER PRIMARY KEY,
                     key BLOB NOT NULL,
                     archive TEXT,
                     last_used_ms INTEGER NOT NULL,
                     value BLOB NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS records_by_key ON records (key, last_used_ms);",
            )?;
            // Lock is released when lock_file is dropped
            Ok(Mutex::new(conn))
        })
    }

    /// The records under `key`, newest first.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the prepared statement borrows the connection"
    )]
    pub(super) async fn records(&self, key: &[u8; 32]) -> anyhow::Result<Vec<Record>> {
        let conn = self.conn()?.lock().await;
        let mut select = conn.prepare_cached(
            "SELECT id, value, archive FROM records WHERE key = ?1 ORDER BY last_used_ms DESC",
        )?;
        let records = select.query_map([key], |row| {
            Ok(Record { id: row.get(0)?, value: row.get(1)?, archive: archive_name(row, 2)? })
        })?;
        Ok(records.collect::<Result<_, _>>()?)
    }

    /// Store a record under `key`, as its newest one. If the key has more than
    /// [`RECORDS_PER_KEY`] then, the least recently used ones are deleted with
    /// their archives.
    pub(super) async fn store(
        &self,
        key: &[u8; 32],
        value: &[u8],
        archive: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut conn = self.conn()?.lock().await;
        let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A key's newest record always has its highest time, even if the clock
        // steps back or two writes share a millisecond.
        transaction.execute(
            "INSERT INTO records (key, value, archive, last_used_ms) VALUES (?1, ?2, ?3, max(
                 CAST(unixepoch('subsec') * 1000 AS INTEGER),
                 (SELECT ifnull(max(last_used_ms), 0) + 1 FROM records WHERE key = ?1)
             ))",
            (key, value, archive),
        )?;
        let deleted: Vec<Option<Str>> = transaction
            .prepare_cached(
                "DELETE FROM records WHERE key = ?1 AND id NOT IN (
                     SELECT id FROM records WHERE key = ?1 ORDER BY last_used_ms DESC LIMIT ?2
                 ) RETURNING archive",
            )?
            .query_map((key, RECORDS_PER_KEY), |row| archive_name(row, 0))?
            .collect::<Result<_, _>>()?;
        transaction.commit()?;
        drop(conn);
        for archive in deleted.into_iter().flatten() {
            // Best-effort: it may already be missing, or on Windows, another
            // process may be using it.
            let _ = std::fs::remove_file(self.dir.join(archive.as_str()).as_path());
        }
        Ok(())
    }

    /// Make the record `id` its key's newest one. Does nothing if another
    /// process deleted it since the lookup. Its id can't belong to a newer record
    /// then: SQLite gives a new record an id above the highest one, and
    /// [`Self::store`] adds its record before it deletes others.
    pub(super) async fn touch(&self, id: i64) -> anyhow::Result<()> {
        self.conn()?.lock().await.execute(
            "UPDATE records SET last_used_ms = max(
                 CAST(unixepoch('subsec') * 1000 AS INTEGER),
                 (SELECT max(last_used_ms) + 1 FROM records
                  WHERE key = (SELECT key FROM records WHERE id = ?1))
             ) WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }
}

/// The archive name in `row`'s column `index`.
fn archive_name(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<Str>> {
    Ok(row.get_ref(index)?.as_str_or_null()?.map(Str::from))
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

    /// Reopening the same cache directory keeps existing entries: the table is
    /// created with `IF NOT EXISTS`, so a second open never wipes the database.
    #[test]
    fn reopening_preserves_existing_entries() {
        let (_tmp, dir) = temp_dir();

        Local::new(dir.clone()).conn().unwrap();
        {
            let conn = open_raw(&dir.join("cache.db"));
            conn.execute(
                "INSERT INTO records (key, value, last_used_ms) VALUES (X'01', X'02', 1)",
                (),
            )
            .unwrap();
        }

        // Reopening must not recreate or clear the table.
        Local::new(dir.clone()).conn().unwrap();

        let count: u32 = open_raw(&dir.join("cache.db"))
            .query_one("SELECT COUNT(*) FROM records", (), |r| r.get(0))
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
            conn.execute(
                "INSERT INTO records (key, value, last_used_ms) VALUES (X'01', X'02', 1)",
                (),
            )
            .unwrap();
        }
        let count_b: u32 = open_raw(&dir_b.join("cache.db"))
            .query_one("SELECT COUNT(*) FROM records", (), |r| r.get(0))
            .unwrap();
        assert_eq!(count_b, 0);
    }

    /// Storing or touching a record makes it its key's newest, even if the
    /// clock stepped back since the last use. A full key drops the least
    /// recently used record with its archive, and other keys keep theirs.
    #[tokio::test]
    async fn key_keeps_its_most_recently_used_records() {
        async fn values(local: &Local, key: &[u8; 32]) -> Vec<u8> {
            local.records(key).await.unwrap().iter().map(|record| record.value[0]).collect()
        }
        let (_tmp, dir) = temp_dir();
        let local = Local::new(dir.clone());
        let (key, other_key) = ([1; 32], [2; 32]);
        let store = async |key: &[u8; 32], value: u8| {
            let archive = vt_str::format!("{value}.tar.zst");
            std::fs::write(dir.join(archive.as_str()).as_path(), "").unwrap();
            local.store(key, &[value], Some(&archive)).await.unwrap();
        };

        store(&other_key, 100).await;
        store(&key, 1).await;
        // As if the clock had been a day ahead when 1 was stored.
        let sql = "UPDATE records SET last_used_ms = last_used_ms + 86400000 WHERE value = X'01'";
        local.conn().unwrap().lock().await.execute(sql, ()).unwrap();
        for value in 2..=8 {
            store(&key, value).await;
        }
        assert_eq!(values(&local, &key).await, [8, 7, 6, 5, 4, 3, 2, 1]);

        let oldest = local.records(&key).await.unwrap().pop().unwrap();
        local.touch(oldest.id).await.unwrap();
        assert_eq!(values(&local, &key).await, [1, 8, 7, 6, 5, 4, 3, 2]);

        store(&key, 9).await;
        assert_eq!(values(&local, &key).await, [9, 1, 8, 7, 6, 5, 4, 3]);
        assert!(!dir.join("2.tar.zst").as_path().exists());
        assert!(dir.join("1.tar.zst").as_path().exists());
        assert_eq!(values(&local, &other_key).await, [100]);
        assert!(dir.join("100.tar.zst").as_path().exists());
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
