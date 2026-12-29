//! The local cache: a folder with a database of entries and their output
//! archives.

use std::{
    fs::File,
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};

use once_cell::sync::OnceCell;
use rusqlite::{Connection, Row, TransactionBehavior};
use rustc_hash::FxHashSet;
use tokio::sync::Mutex;
use uuid::Uuid;
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
use vt_str::Str;

use super::{
    CacheEntry, CacheHit, CacheHitSource, CacheMiss,
    entries::decode_value,
    validation::{EntryMiss, MissReason, Validation},
};

/// How many records a key keeps.
const RECORDS_PER_KEY: u32 = 8;

/// How long a record is kept after its last use. Long enough that a holiday or
/// work on another branch doesn't lose results, and short enough that those of
/// renamed or removed tasks, which nothing else deletes, don't pile up.
const MAX_UNUSED: Duration = Duration::from_hours(30 * 24);

/// How old an archive that no record names must be to be deleted. A run writes
/// the archive before it stores the record, so a new one may be about to get
/// its record from another process. That takes moments, and a day leaves room
/// for a suspended computer.
const MIN_ORPHAN_AGE: Duration = Duration::from_hours(24);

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
    /// The record `id` is a hit.
    Hit {
        id: i64,
        hit: CacheHit,
    },
    Miss(CacheMiss),
    /// An entry is valid, but restoring it could leave files of newer runs next
    /// to its own, so the task must run. The miss says how a newer run differs.
    Leftovers(CacheMiss),
}

/// Look for a hit in `records`, which [`Local::records`] returned. A record
/// that doesn't decode is an error.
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
/// output names have a hash every time, instead of hitting. Runs of
/// other tasks that write to the same folder don't count either, even with the
/// same command.
pub(super) fn resolve(records: Vec<Record>, validation: &Validation) -> anyhow::Result<Lookup> {
    let mut reason = MissReason::default();
    let mut newer_outputs: FxHashSet<RelativePathBuf> = FxHashSet::default();
    for Record { id, value, archive } in records {
        let entry: CacheEntry = decode_value(&value)?;
        let outputs = entry.value.outputs.as_deref().unwrap_or_default();
        if let Err(miss) = validation.check(&entry, reason.file_check(validation))? {
            if matches!(miss, EntryMiss::Invalid(_)) {
                newer_outputs.extend(outputs.iter().cloned());
            }
            reason.add(miss);
            continue;
        }
        if newer_outputs.iter().all(|path| outputs.binary_search(path).is_ok()) {
            let baseline = Validation::describe(&entry, validation.file_check);
            let source = CacheHitSource::Local;
            let hit = CacheHit { entry: Box::new(entry), archive, source, baseline };
            return Ok(Lookup::Hit { id, hit });
        }
        return Ok(Lookup::Leftovers(reason.into_miss()));
    }
    Ok(Lookup::Miss(reason.into_miss()))
}

#[derive(Debug)]
pub(super) struct Local {
    /// The database, opened by the first lookup or update (see [`Self::conn`]).
    /// While it's open, Windows can't delete a folder that holds it, such as
    /// `node_modules`, so tasks that don't use the cache must not open it.
    conn: OnceCell<Mutex<Connection>>,
    /// The folder that holds the database and the output archives.
    dir: AbsolutePathBuf,
    /// Whether a record was stored since the last [`Self::clean_up`].
    stored: AtomicBool,
}

impl Local {
    /// The database in `dir` is opened on first use.
    pub(super) const fn new(dir: AbsolutePathBuf) -> Self {
        Self { conn: OnceCell::new(), dir, stored: AtomicBool::new(false) }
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
            // With `AUTOINCREMENT`, the id of a deleted record is never used again, so a
            // hit can't touch a record that another process stored since the lookup.
            //
            // `value` is last because it can be large, and SQLite reads through it to
            // get to the columns after it.
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS records (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     key BLOB NOT NULL,
                     archive TEXT,
                     last_used_ms INTEGER NOT NULL,
                     value BLOB NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS records_by_key ON records (key);
                 CREATE INDEX IF NOT EXISTS records_by_time ON records (last_used_ms);",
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

    /// Store a record under `key`, as the newest one. If the key has more than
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
        // The newest record always has the highest time, even if the clock
        // steps back or two writes share a millisecond.
        transaction.execute(
            "INSERT INTO records (key, value, archive, last_used_ms) VALUES (?1, ?2, ?3, max(
                 CAST(unixepoch('subsec') * 1000 AS INTEGER),
                 (SELECT ifnull(max(last_used_ms), 0) + 1 FROM records)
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
        self.stored.store(true, Ordering::Relaxed);
        for archive in deleted.into_iter().flatten() {
            // Best-effort: it may already be missing, or on Windows, another
            // process may be using it.
            let _ = std::fs::remove_file(self.dir.join(archive.as_str()).as_path());
        }
        Ok(())
    }

    /// Make the record `id` the newest one. Returns whether it still exists:
    /// another process may have deleted it since the lookup.
    pub(super) async fn touch(&self, id: i64) -> anyhow::Result<bool> {
        let updated = self.conn()?.lock().await.execute(
            "UPDATE records SET last_used_ms = max(
                 CAST(unixepoch('subsec') * 1000 AS INTEGER),
                 (SELECT max(last_used_ms) + 1 FROM records)
             ) WHERE id = ?1",
            [id],
        )?;
        Ok(updated > 0)
    }

    /// Delete the records unused for [`MAX_UNUSED`], and the archives older
    /// than [`MIN_ORPHAN_AGE`] that no record names: those of the deleted
    /// records, and those that a crash or a failed deletion left. Does nothing
    /// if no record was stored since the last call, so that runs that add
    /// nothing to the cache don't pay for it.
    pub(super) async fn clean_up(&self) -> anyhow::Result<()> {
        if !self.stored.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        let start = Instant::now();
        let max_unused_ms = i64::try_from(MAX_UNUSED.as_millis())?;
        // One statement, so a record that another process uses meanwhile is
        // either renewed first and kept, or gone when `touch` looks for it.
        let records = self.conn()?.lock().await.execute(
            "DELETE FROM records
             WHERE last_used_ms < CAST(unixepoch('subsec') * 1000 AS INTEGER) - ?1",
            [max_unused_ms],
        )?;

        // The files are listed before the names are read, so a record stored in
        // between keeps its archive. They are read from the database that is in
        // the folder now: if a task replaced the folder, as with `node_modules`
        // from an archive, the open one doesn't know the new folder's archives.
        let mut orphans = self.old_archives()?;
        let conn = Connection::open(self.dir.join("cache.db").as_path())?;
        let mut select = conn.prepare("SELECT archive FROM records WHERE archive IS NOT NULL")?;
        let mut rows = select.query(())?;
        while let Some(row) = rows.next()? {
            orphans.remove(row.get_ref(0)?.as_str()?);
        }
        for archive in &orphans {
            if let Err(err) = std::fs::remove_file(self.dir.join(archive.as_str()).as_path()) {
                // The next cleanup tries again. Another process may have
                // deleted it already, or on Windows, be using it.
                tracing::debug!(?err, %archive, "failed to delete an unused output archive");
            }
        }
        tracing::debug!(
            records,
            archives = orphans.len(),
            elapsed = ?start.elapsed(),
            "deleted unused cache entries"
        );
        Ok(())
    }

    /// The names of the archives in the cache folder that are older than
    /// [`MIN_ORPHAN_AGE`].
    fn old_archives(&self) -> io::Result<FxHashSet<Str>> {
        let now = SystemTime::now();
        let mut archives = FxHashSet::default();
        for file in std::fs::read_dir(self.dir.as_path())? {
            let file = file?;
            let name = file.file_name();
            let Some(name) = name.to_str() else { continue };
            // A download that was killed leaves a `.tmp` file, which no record names.
            let id = name.strip_suffix(".tmp").unwrap_or(name).strip_suffix(".tar.zst");
            if id.is_none_or(|id| Uuid::try_parse(id).is_err()) {
                continue;
            }
            // Another process may have just deleted it.
            let Ok(modified) = file.metadata().and_then(|metadata| metadata.modified()) else {
                continue;
            };
            if now.duration_since(modified).is_ok_and(|age| age > MIN_ORPHAN_AGE) {
                archives.insert(Str::from(name));
            }
        }
        Ok(archives)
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

    /// Storing or touching a record makes it the newest, even if the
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

    const MINUTE: Duration = Duration::from_mins(1);

    /// The file name of the archive `id`.
    fn archive(id: u128) -> Str {
        vt_str::format!("{}.tar.zst", Uuid::from_u128(id))
    }

    /// Write a file into the cache folder that was modified `age` ago.
    fn write_aged(dir: &AbsolutePath, name: &str, age: Duration) {
        let file = File::create(dir.join(name).as_path()).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    /// Store a record with the value `[id]` and the archive `id`, both last
    /// used `unused` ago.
    async fn store_aged(local: &Local, id: u8, unused: Duration) {
        let name = archive(id.into());
        write_aged(&local.dir, &name, unused);
        local.store(&[id; 32], &[id], Some(&name)).await.unwrap();
        let unused_ms = i64::try_from(unused.as_millis()).unwrap();
        let sql = "UPDATE records SET last_used_ms =
             CAST(unixepoch('subsec') * 1000 AS INTEGER) - ?2 WHERE value = ?1";
        local.conn().unwrap().lock().await.execute(sql, ([id], unused_ms)).unwrap();
    }

    /// Whether the record `id` and its archive exist.
    async fn exists(local: &Local, id: u8) -> (bool, bool) {
        let records = local.records(&[id; 32]).await.unwrap();
        (!records.is_empty(), local.dir.join(archive(id.into()).as_str()).as_path().exists())
    }

    /// Records unused for more than 30 days are deleted with their archives.
    /// One that this run hit isn't unused, however old it was.
    #[tokio::test]
    async fn clean_up_deletes_unused_records() {
        let (_tmp, dir) = temp_dir();
        let local = Local::new(dir);
        store_aged(&local, 1, MAX_UNUSED + MINUTE).await;
        store_aged(&local, 2, MAX_UNUSED.saturating_sub(MINUTE)).await;
        store_aged(&local, 3, MAX_UNUSED + MINUTE).await;
        let hit = local.records(&[3; 32]).await.unwrap().pop().unwrap();
        assert!(local.touch(hit.id).await.unwrap());
        let deleted = local.records(&[1; 32]).await.unwrap().pop().unwrap();

        local.clean_up().await.unwrap();

        assert_eq!(exists(&local, 1).await, (false, false));
        assert_eq!(exists(&local, 2).await, (true, true));
        assert_eq!(exists(&local, 3).await, (true, true));
        // A lookup that found the record before it was deleted has no hit.
        assert!(!local.touch(deleted.id).await.unwrap());
    }

    /// Archives that no record names are deleted once they are a day old, also
    /// if another process stored the record that names one. No other file is.
    #[tokio::test]
    async fn clean_up_deletes_only_old_archives_without_a_record() {
        let (_tmp, dir) = temp_dir();
        let local = Local::new(dir.clone());
        store_aged(&local, 1, Duration::ZERO).await;
        let other_process = Local::new(dir.clone());
        store_aged(&other_process, 2, MIN_ORPHAN_AGE * 2).await;
        write_aged(&dir, &archive(3), MIN_ORPHAN_AGE + MINUTE);
        write_aged(&dir, &archive(4), MIN_ORPHAN_AGE.saturating_sub(MINUTE));
        let old_download = vt_str::format!("{}.tmp", archive(5));
        let new_download = vt_str::format!("{}.tmp", archive(6));
        write_aged(&dir, &old_download, MIN_ORPHAN_AGE + MINUTE);
        write_aged(&dir, &new_download, MIN_ORPHAN_AGE.saturating_sub(MINUTE));
        // Not archives by name.
        let others = ["last-summary.json", "other.tar.zst", "other.tmp"];
        for name in others {
            write_aged(&dir, name, MAX_UNUSED * 2);
        }

        local.clean_up().await.unwrap();

        assert_eq!(exists(&local, 2).await, (true, true));
        assert!(!dir.join(archive(3).as_str()).as_path().exists());
        assert!(dir.join(archive(4).as_str()).as_path().exists());
        assert!(!dir.join(old_download.as_str()).as_path().exists());
        assert!(dir.join(new_download.as_str()).as_path().exists());
        for name in others {
            assert!(dir.join(name).as_path().exists(), "{name}");
        }
        assert!(dir.join("cache.db").as_path().exists());
    }

    /// If the cache folder was replaced while its database was open, the new
    /// folder's records keep their archives. Windows can't replace the folder
    /// while the database is open.
    #[cfg(unix)]
    #[tokio::test]
    async fn clean_up_keeps_the_archives_of_a_replaced_folder() {
        let (_tmp, base) = temp_dir();
        let (dir, new_dir) = (base.join("cache"), base.join("new"));
        for dir in [&dir, &new_dir] {
            std::fs::create_dir(dir.as_path()).unwrap();
        }
        let local = Local::new(dir.clone());
        store_aged(&local, 1, Duration::ZERO).await;
        store_aged(&Local::new(new_dir.clone()), 2, MIN_ORPHAN_AGE * 2).await;
        std::fs::remove_dir_all(dir.as_path()).unwrap();
        std::fs::rename(new_dir.as_path(), dir.as_path()).unwrap();

        // Whether the deletion of records fails then depends on SQLite.
        let _ = local.clean_up().await;

        assert_eq!(exists(&Local::new(dir), 2).await, (true, true));
    }

    /// Without a new record since the last cleanup, nothing is deleted, and
    /// the database isn't opened.
    #[tokio::test]
    async fn clean_up_needs_a_stored_record() {
        let (_tmp, dir) = temp_dir();
        let local = Local::new(dir.clone());
        local.clean_up().await.unwrap();
        assert_eq!(std::fs::read_dir(dir.as_path()).unwrap().count(), 0);

        store_aged(&local, 1, Duration::ZERO).await;
        local.clean_up().await.unwrap();
        write_aged(&dir, &archive(2), MAX_UNUSED);
        local.clean_up().await.unwrap();
        assert!(dir.join(archive(2).as_str()).as_path().exists());

        store_aged(&local, 3, Duration::ZERO).await;
        local.clean_up().await.unwrap();
        assert!(!dir.join(archive(2).as_str()).as_path().exists());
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
