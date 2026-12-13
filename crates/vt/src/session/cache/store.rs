//! The local store: one SQLite database and one folder of output archives,
//! shared by every worktree that names the same folder.
//!
//! | Table            | Key                                           | Value                                   |
//! | ---------------- | --------------------------------------------- | --------------------------------------- |
//! | `index_entries`  | Weak fingerprint, selector digest             | Created and last-used times             |
//! | `selectors`      | Selector digest                               | The compressed selector                 |
//! | `results`        | Trust class, strong fingerprint, envs' digest | The result, created and last-used times |
//! | `last_runs`      | Worktree, task identity                       | The run's key, selector and result      |
//! | `config_outputs` | Worktree, configuration                       | The files its runs and hits put there   |
//! | `task_configs`   | Worktree, task identity, configuration        | When the task first ran or hit under it |
//! | `folder_cleaning`| Task identity, folder, configuration          | What its last run did there, and when   |
//! | `last_summaries` | Worktree                                      | The last run's summary                  |
//!
//! Records hold paths relative to the workspace root, so one worktree's
//! records fit another's. A worktree is named by its workspace root's path.
//!
//! `config_outputs`, `task_configs` and `folder_cleaning` hold what
//! `super::owned` describes. A configuration is a weak fingerprint with an
//! envs' digest (see `super::model::configuration`). A row of
//! `folder_cleaning` says what a run of a configuration was last seen to do
//! to the files its siblings own directly in a folder: clean the folder of
//! them, or spare them. The rows name no worktree: what the runs of one
//! worktree showed holds for the hits of every other.
//!
//! A strong fingerprint holds one result for each state of the envs the
//! task's tools asked for: those envs are in no fingerprint, and a lookup
//! takes the first result whose envs match the current ones.

use std::{
    fs::File,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, ErrorCode, OptionalExtension as _, TransactionBehavior, params};
use rustc_hash::FxHashSet;
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

use super::model::{Digest, TrustClass};

/// A last-use time is rewritten once it's this old, so a hit on a record used
/// moments ago writes nothing.
const LAST_USE_GRANULARITY: Duration = Duration::from_secs(60 * 60);

/// Seconds since the Unix epoch, as the store's time columns hold them.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// When the store removes what nobody used.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Index entries, results and their archives go this long after their
    /// last use, unless a worktree's last run names them.
    pub record_age: Duration,
    /// A worktree's last runs, owned outputs and summary go this long after
    /// its last run, and what a configuration does in a folder this long
    /// after a run last showed it.
    pub idle_worktree: Duration,
    /// A project's whole directory goes this long after its last run.
    pub idle_project: Duration,
    /// A run trims at most this often.
    pub trim_interval: Duration,
    /// An archive that no result names goes once it's this old. A crash
    /// between writing an archive and recording its result leaves one.
    pub orphan_archive_age: Duration,
}

impl Limits {
    pub const DEFAULT: Self = Self {
        record_age: Duration::from_secs(7 * 24 * 60 * 60),
        idle_worktree: Duration::from_secs(30 * 24 * 60 * 60),
        idle_project: Duration::from_secs(30 * 24 * 60 * 60),
        trim_interval: Duration::from_secs(24 * 60 * 60),
        orphan_archive_age: Duration::from_secs(60 * 60),
    };
}

/// A selector the index lists for a weak fingerprint.
#[derive(Debug)]
pub struct Candidate {
    pub digest: Digest,
    /// The compressed selector.
    pub selector: Vec<u8>,
}

/// A result the store holds for a strong fingerprint.
#[derive(Debug)]
pub struct StoredResult {
    /// The digest of the envs that the tools of the result's run asked for.
    pub envs: Digest,
    /// The encoded result.
    pub value: Vec<u8>,
}

/// A worktree's last run of a task.
#[derive(Debug)]
pub struct LastRun {
    /// The encoded `CacheEntryKey` of the run: its weak-fingerprint fields.
    pub key: Vec<u8>,
    pub selector: Digest,
    pub trust: TrustClass,
    pub strong: Digest,
    pub envs: Digest,
}

/// Everything one run of a task records.
#[derive(Debug, Clone, Copy)]
pub struct Record<'a> {
    pub worktree: &'a str,
    /// The encoded task identity.
    pub task: &'a [u8],
    /// The encoded `CacheEntryKey`.
    pub key: &'a [u8],
    pub weak: &'a Digest,
    pub selector_digest: &'a Digest,
    /// The compressed selector, to record with an index entry. `None` for a
    /// task without inference: its one selector is the empty one, which a
    /// lookup tries without reading the index.
    pub selector: Option<&'a [u8]>,
    pub trust: TrustClass,
    pub strong: &'a Digest,
    /// The digest of the envs that the run's tools asked for.
    pub envs: &'a Digest,
    /// The encoded result.
    pub value: &'a [u8],
    /// The result's output archive, relative to the store's folder.
    pub archive: Option<&'a str>,
}

/// What a run or a hit of a configuration left in a worktree (see
/// `super::owned`).
#[derive(Debug, Clone, Copy)]
pub struct OutputsRecord<'a> {
    pub worktree: &'a str,
    /// The encoded task identity.
    pub task: &'a [u8],
    /// The configuration that ran or hit.
    pub config: &'a Digest,
    /// The encoded files the configuration owns now. `None` when it owns
    /// none.
    pub files: Option<&'a [u8]>,
    /// What the run was seen to do to the files that the siblings of
    /// `config` under `task` own directly in a folder: each folder, with
    /// whether the run cleans it of them or spares them.
    pub seen: &'a [(&'a str, bool)],
}

/// A record a hit used.
#[derive(Debug, Clone, Copy)]
pub struct Used {
    pub weak: Digest,
    pub selector: Digest,
    pub trust: TrustClass,
    pub strong: Digest,
    /// The digest of the envs that the tools of the result's run asked for.
    pub envs: Digest,
}

#[derive(Debug)]
pub struct LocalStore {
    conn: Mutex<Connection>,
    /// The folder that holds the database and the output archives.
    dir: AbsolutePathBuf,
}

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS index_entries (
        weak BLOB NOT NULL,
        selector BLOB NOT NULL,
        created INTEGER NOT NULL,
        last_used INTEGER NOT NULL,
        PRIMARY KEY (weak, selector)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS selectors (digest BLOB PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS results (
        trust INTEGER NOT NULL,
        strong BLOB NOT NULL,
        envs BLOB NOT NULL,
        value BLOB NOT NULL,
        archive TEXT,
        created INTEGER NOT NULL,
        last_used INTEGER NOT NULL,
        PRIMARY KEY (trust, strong, envs)
    );
    CREATE TABLE IF NOT EXISTS last_runs (
        worktree TEXT NOT NULL,
        task BLOB NOT NULL,
        key BLOB NOT NULL,
        weak BLOB NOT NULL,
        selector BLOB NOT NULL,
        trust INTEGER NOT NULL,
        strong BLOB NOT NULL,
        envs BLOB NOT NULL,
        updated INTEGER NOT NULL,
        PRIMARY KEY (worktree, task)
    );
    CREATE TABLE IF NOT EXISTS config_outputs (
        worktree TEXT NOT NULL,
        config BLOB NOT NULL,
        files BLOB NOT NULL,
        updated INTEGER NOT NULL,
        PRIMARY KEY (worktree, config)
    );
    CREATE TABLE IF NOT EXISTS task_configs (
        worktree TEXT NOT NULL,
        task BLOB NOT NULL,
        config BLOB NOT NULL,
        updated INTEGER NOT NULL,
        PRIMARY KEY (worktree, task, config)
    );
    CREATE TABLE IF NOT EXISTS folder_cleaning (
        task BLOB NOT NULL,
        folder TEXT NOT NULL,
        config BLOB NOT NULL,
        cleans INTEGER NOT NULL,
        updated INTEGER NOT NULL,
        PRIMARY KEY (task, folder, config)
    );
    CREATE TABLE IF NOT EXISTS last_summaries (
        worktree TEXT PRIMARY KEY,
        value BLOB NOT NULL,
        updated INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
";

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
pub(super) fn enable_wal(conn: &Connection) -> rusqlite::Result<()> {
    let is_wal = conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| {
        Ok(row.get_ref(0)?.as_str()?.eq_ignore_ascii_case("wal"))
    })?;
    if is_wal {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
    }
    Ok(())
}

/// SQLite reports the database as damaged, or as something else than a
/// database.
fn is_damaged(err: &rusqlite::Error) -> bool {
    matches!(err.sqlite_error_code(), Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase))
}

/// Another connection held the write lock for longer than this one waits.
fn is_busy(err: &rusqlite::Error) -> bool {
    matches!(err.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

fn digest_column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Digest> {
    let bytes = row.get_ref(index)?.as_blob()?;
    Digest::from_slice(bytes).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Blob,
            "not a 256-bit digest".into(),
        )
    })
}

fn trust_column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<TrustClass> {
    TrustClass::from_column(row.get(index)?).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Integer,
            "not a trust class".into(),
        )
    })
}

impl LocalStore {
    /// Open the store in `dir`, creating the folder and the database if
    /// they're missing. A database SQLite reports as damaged is deleted with
    /// its archives, and the store starts empty.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be created or written, or the
    /// database can't be opened.
    pub fn open(dir: &AbsolutePath) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        // A file lock keeps processes that start together from initializing
        // the database at once. It's released when `lock_file` is dropped.
        let lock_file = File::create(dir.join("db_open.lock").as_path())?;
        lock_file.lock()?;
        let conn = match Self::connect(dir) {
            Err(err) if is_damaged(&err) => {
                tracing::warn!(?err, "the task cache database is damaged, starting empty");
                Self::remove_contents(dir);
                Self::connect(dir)?
            }
            connected => connected?,
        };
        Ok(Self { conn: Mutex::new(conn), dir: dir.to_absolute_path_buf() })
    }

    fn connect(dir: &AbsolutePath) -> rusqlite::Result<Connection> {
        let conn = Connection::open(dir.join("cache.db").as_path())?;
        enable_wal(&conn)?;
        // The cache version is in the folder's name, so a database here has
        // the current tables or none. On an existing database the creates
        // are schema lookups that write nothing.
        conn.execute_batch(SCHEMA)?;
        Ok(conn)
    }

    /// Remove the database and the archives, leaving the folder.
    fn remove_contents(dir: &AbsolutePath) {
        for name in ["cache.db", "cache.db-wal", "cache.db-shm"] {
            let _ = std::fs::remove_file(dir.join(name).as_path());
        }
        let _ = std::fs::remove_dir_all(dir.join("archives").as_path());
    }

    /// The folder that holds the database and the output archives.
    pub fn dir(&self) -> &AbsolutePath {
        &self.dir
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run a read. A database that turns out damaged is replaced with an
    /// empty one, and the read finds nothing.
    fn read<T: Default>(
        &self,
        read: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> anyhow::Result<T> {
        let mut conn = self.conn();
        match read(&conn) {
            Err(err) if is_damaged(&err) => {
                self.start_empty(&mut conn, &err)?;
                Ok(T::default())
            }
            done => Ok(done?),
        }
    }

    /// Run a write in one transaction. A write that waits too long for
    /// another connection is dropped, so a later run misses. A database that
    /// turns out damaged is replaced with an empty one.
    fn write(
        &self,
        write: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<()>,
    ) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let written = (|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            write(&tx)?;
            tx.commit()
        })();
        match written {
            Err(err) if is_busy(&err) => {
                tracing::warn!(?err, "dropped a task cache write: the database is busy");
                Ok(())
            }
            Err(err) if is_damaged(&err) => self.start_empty(&mut conn, &err),
            done => Ok(done?),
        }
    }

    fn start_empty(&self, conn: &mut Connection, err: &rusqlite::Error) -> anyhow::Result<()> {
        tracing::warn!(?err, "the task cache database is damaged, starting empty");
        // Close the damaged database before its files go.
        *conn = Connection::open_in_memory()?;
        Self::remove_contents(&self.dir);
        *conn = Self::connect(&self.dir)?;
        Ok(())
    }

    /// At most `limit` selectors the index lists for `weak`: the one that
    /// this worktree's last run of `task` used, then the most recently used.
    pub fn candidates(
        &self,
        weak: &Digest,
        worktree: &str,
        task: &[u8],
        limit: usize,
    ) -> anyhow::Result<Vec<Candidate>> {
        self.read(|conn| {
            let mut select = conn.prepare_cached(
                "SELECT s.digest, s.value
                 FROM index_entries i JOIN selectors s ON s.digest = i.selector
                 WHERE i.weak = ?1
                 ORDER BY
                    i.selector IS (SELECT selector FROM last_runs WHERE worktree = ?2 AND task = ?3) DESC,
                    i.last_used DESC, i.created DESC, i.selector
                 LIMIT ?4",
            )?;
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            select
                .query_map(params![weak.as_bytes(), worktree, task, limit], |row| {
                    Ok(Candidate { digest: digest_column(row, 0)?, selector: row.get(1)? })
                })?
                .collect()
        })
    }

    /// The compressed selector `digest`, if the store has it.
    pub fn selector(&self, digest: &Digest) -> anyhow::Result<Option<Vec<u8>>> {
        self.read(|conn| {
            conn.prepare_cached("SELECT value FROM selectors WHERE digest = ?1")?
                .query_row([digest.as_bytes()], |row| row.get(0))
                .optional()
        })
    }

    /// At most `limit` results that runs of the class `trust` stored for
    /// `strong`, the most recently used first: one for each state of the envs
    /// their tools asked for.
    pub fn results(
        &self,
        trust: TrustClass,
        strong: &Digest,
        limit: usize,
    ) -> anyhow::Result<Vec<StoredResult>> {
        self.read(|conn| {
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            conn.prepare_cached(
                "SELECT envs, value FROM results WHERE trust = ?1 AND strong = ?2
                 ORDER BY last_used DESC, created DESC, envs
                 LIMIT ?3",
            )?
            .query_map(params![trust.as_column(), strong.as_bytes(), limit], |row| {
                Ok(StoredResult { envs: digest_column(row, 0)?, value: row.get(1)? })
            })?
            .collect()
        })
    }

    /// The encoded result that a run of the class `trust` stored for `strong`
    /// when its tools got the envs that `envs` digests.
    pub fn result(
        &self,
        trust: TrustClass,
        strong: &Digest,
        envs: &Digest,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        self.read(|conn| {
            conn.prepare_cached(
                "SELECT value FROM results WHERE trust = ?1 AND strong = ?2 AND envs = ?3",
            )?
            .query_row(params![trust.as_column(), strong.as_bytes(), envs.as_bytes()], |row| {
                row.get(0)
            })
            .optional()
        })
    }

    /// Forget a result whose archive is gone. The row goes, and the archive
    /// with it if a file is still there.
    pub fn remove_result(
        &self,
        trust: TrustClass,
        strong: &Digest,
        envs: &Digest,
    ) -> anyhow::Result<()> {
        let mut archive: Option<Str> = None;
        self.write(|tx| {
            archive = tx
                .prepare_cached(
                    "DELETE FROM results WHERE trust = ?1 AND strong = ?2 AND envs = ?3
                     RETURNING archive",
                )?
                .query_row(params![trust.as_column(), strong.as_bytes(), envs.as_bytes()], |row| {
                    row.get::<_, Option<Box<str>>>(0)
                })
                .optional()?
                .flatten()
                .map(|archive| Str::from(&*archive));
            Ok(())
        })?;
        if let Some(archive) = archive {
            let _ = std::fs::remove_file(self.dir.join(archive.as_str()).as_path());
        }
        Ok(())
    }

    /// This worktree's last run of `task`.
    pub fn last_run(&self, worktree: &str, task: &[u8]) -> anyhow::Result<Option<LastRun>> {
        self.read(|conn| {
            conn.prepare_cached(
                "SELECT key, selector, trust, strong, envs FROM last_runs
                 WHERE worktree = ?1 AND task = ?2",
            )?
            .query_row(params![worktree, task], |row| {
                Ok(LastRun {
                    key: row.get(0)?,
                    selector: digest_column(row, 1)?,
                    trust: trust_column(row, 2)?,
                    strong: digest_column(row, 3)?,
                    envs: digest_column(row, 4)?,
                })
            })
            .optional()
        })
    }

    /// Record a run of a task: its selector and an index entry, unless the
    /// task has no inference, its result, and that it's this worktree's last
    /// run of the task. One transaction holds them all, so another worktree
    /// sees the result with its selector or not at all.
    pub fn record(&self, record: &Record<'_>, now: i64) -> anyhow::Result<()> {
        self.write(|tx| {
            if let Some(selector) = record.selector {
                tx.prepare_cached(
                    "INSERT OR IGNORE INTO selectors (digest, value) VALUES (?1, ?2)",
                )?
                .execute(params![record.selector_digest.as_bytes(), selector])?;
                tx.prepare_cached(
                    "INSERT INTO index_entries (weak, selector, created, last_used)
                     VALUES (?1, ?2, ?3, ?3)
                     ON CONFLICT (weak, selector) DO UPDATE SET last_used = ?3",
                )?
                .execute(params![
                    record.weak.as_bytes(),
                    record.selector_digest.as_bytes(),
                    now
                ])?;
            }
            tx.prepare_cached(
                "INSERT INTO results (trust, strong, envs, value, archive, created, last_used)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                 ON CONFLICT (trust, strong, envs)
                 DO UPDATE SET value = ?4, archive = ?5, last_used = ?6",
            )?
            .execute(params![
                record.trust.as_column(),
                record.strong.as_bytes(),
                record.envs.as_bytes(),
                record.value,
                record.archive,
                now
            ])?;
            Self::upsert_last_run(
                tx,
                record.worktree,
                record.task,
                record.key,
                &Used {
                    weak: *record.weak,
                    selector: *record.selector_digest,
                    trust: record.trust,
                    strong: *record.strong,
                    envs: *record.envs,
                },
                now,
            )
        })
    }

    /// Record a selector another machine made, with an index entry, so later
    /// lookups compute its strong fingerprint without fetching it.
    pub fn record_selector(
        &self,
        weak: &Digest,
        digest: &Digest,
        selector: &[u8],
        now: i64,
    ) -> anyhow::Result<()> {
        self.write(|tx| {
            tx.prepare_cached("INSERT OR IGNORE INTO selectors (digest, value) VALUES (?1, ?2)")?
                .execute(params![digest.as_bytes(), selector])?;
            tx.prepare_cached(
                "INSERT OR IGNORE INTO index_entries (weak, selector, created, last_used)
                 VALUES (?1, ?2, ?3, ?3)",
            )?
            .execute(params![weak.as_bytes(), digest.as_bytes(), now])?;
            Ok(())
        })
    }

    fn upsert_last_run(
        tx: &rusqlite::Transaction<'_>,
        worktree: &str,
        task: &[u8],
        key: &[u8],
        used: &Used,
        now: i64,
    ) -> rusqlite::Result<()> {
        tx.prepare_cached(
            "INSERT INTO last_runs
                (worktree, task, key, weak, selector, trust, strong, envs, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (worktree, task) DO UPDATE SET
                key = ?3, weak = ?4, selector = ?5, trust = ?6, strong = ?7, envs = ?8,
                updated = ?9",
        )?
        .execute(params![
            worktree,
            task,
            key,
            used.weak.as_bytes(),
            used.selector.as_bytes(),
            used.trust.as_column(),
            used.strong.as_bytes(),
            used.envs.as_bytes(),
            now
        ])?;
        Ok(())
    }

    /// Name the records a hit used as this worktree's last run of `task`.
    pub fn set_last_run(
        &self,
        worktree: &str,
        task: &[u8],
        key: &[u8],
        used: &Used,
        now: i64,
    ) -> anyhow::Result<()> {
        self.write(|tx| Self::upsert_last_run(tx, worktree, task, key, used, now))
    }

    /// The encoded files that the configuration `config` owns in `worktree`
    /// (see `super::owned`), if it owns any.
    pub fn config_outputs(
        &self,
        worktree: &str,
        config: &Digest,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        self.read(|conn| {
            conn.prepare_cached(
                "SELECT files FROM config_outputs WHERE worktree = ?1 AND config = ?2",
            )?
            .query_row(params![worktree, config.as_bytes()], |row| row.get(0))
            .optional()
        })
    }

    /// The encoded files of each configuration that `task` ran or hit under
    /// in `worktree`, and that owns any there, in the order of the
    /// configurations' digests.
    pub fn task_outputs(
        &self,
        worktree: &str,
        task: &[u8],
    ) -> anyhow::Result<Vec<(Digest, Vec<u8>)>> {
        self.read(|conn| {
            conn.prepare_cached(
                "SELECT c.config, o.files
                 FROM task_configs c
                 JOIN config_outputs o ON o.worktree = c.worktree AND o.config = c.config
                 WHERE c.worktree = ?1 AND c.task = ?2
                 ORDER BY c.config",
            )?
            .query_map(params![worktree, task], |row| Ok((digest_column(row, 0)?, row.get(1)?)))?
            .collect()
        })
    }

    /// The folders that a hit of `config` under `task` cleans of its
    /// siblings' files, sorted: those a run of `config` was last seen to
    /// clean, and those where no run showed what `config` does and a run of
    /// another configuration of the task cleans. A folder that a run of
    /// `config` was last seen to spare is never among them.
    pub fn cleaned_folders(&self, task: &[u8], config: &Digest) -> anyhow::Result<Vec<Str>> {
        self.read(|conn| {
            conn.prepare_cached(
                "SELECT DISTINCT seen.folder
                 FROM folder_cleaning seen
                 WHERE seen.task = ?1 AND seen.cleans AND (
                    seen.config = ?2 OR NOT EXISTS (
                        SELECT 1 FROM folder_cleaning own
                        WHERE own.task = seen.task AND own.folder = seen.folder
                          AND own.config = ?2))
                 ORDER BY seen.folder",
            )?
            .query_map(params![task, config.as_bytes()], |row| {
                Ok(Str::from(&*row.get::<_, Box<str>>(0)?))
            })?
            .collect()
        })
    }

    /// Record what a run or a hit of a configuration left in a worktree:
    /// that the task ran or hit under the configuration, the files the
    /// configuration owns now, and what the run was seen to do in the
    /// folders of its siblings' files, which replaces what an earlier run
    /// showed. One transaction holds them all. Returns whether that changed
    /// what the store holds: what is already there isn't written again, and
    /// a folder where a run did the same within the last hour keeps its
    /// time.
    pub fn record_outputs(&self, outputs: &OutputsRecord<'_>, now: i64) -> anyhow::Result<bool> {
        let OutputsRecord { worktree, task, config, files, seen } = *outputs;
        let config = config.as_bytes();
        let fresh_since = now - seconds(LAST_USE_GRANULARITY);
        // What the store already holds: the files, the task's link to the
        // configuration, and what the run did in each folder, by its place
        // in `seen`. A read that finds a damaged database holds none of
        // them.
        let (same_files, linked, known): (bool, bool, Vec<usize>) = self.read(|conn| {
            let stored: Option<Vec<u8>> = conn
                .prepare_cached(
                    "SELECT files FROM config_outputs WHERE worktree = ?1 AND config = ?2",
                )?
                .query_row(params![worktree, config], |row| row.get(0))
                .optional()?;
            let linked = conn
                .prepare_cached(
                    "SELECT 1 FROM task_configs WHERE worktree = ?1 AND task = ?2 AND config = ?3",
                )?
                .exists(params![worktree, task, config])?;
            let mut shown = conn.prepare_cached(
                "SELECT 1 FROM folder_cleaning
                 WHERE task = ?1 AND folder = ?2 AND config = ?3 AND cleans = ?4
                   AND updated >= ?5",
            )?;
            let mut known = Vec::new();
            for (index, (folder, cleans)) in seen.iter().enumerate() {
                if shown.exists(params![task, folder, config, cleans, fresh_since])? {
                    known.push(index);
                }
            }
            Ok((stored.as_deref() == files, linked, known))
        })?;
        if same_files && linked && known.len() == seen.len() {
            return Ok(false);
        }
        self.write(|tx| {
            if !linked {
                tx.prepare_cached(
                    "INSERT OR IGNORE INTO task_configs (worktree, task, config, updated)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![worktree, task, config, now])?;
            }
            match files {
                _ if same_files => {}
                Some(files) => {
                    tx.prepare_cached(
                        "INSERT INTO config_outputs (worktree, config, files, updated)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (worktree, config) DO UPDATE SET files = ?3, updated = ?4",
                    )?
                    .execute(params![worktree, config, files, now])?;
                }
                None => {
                    tx.prepare_cached(
                        "DELETE FROM config_outputs WHERE worktree = ?1 AND config = ?2",
                    )?
                    .execute(params![worktree, config])?;
                }
            }
            let mut show = tx.prepare_cached(
                "INSERT INTO folder_cleaning (task, folder, config, cleans, updated)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (task, folder, config) DO UPDATE SET cleans = ?4, updated = ?5",
            )?;
            for (index, (folder, cleans)) in seen.iter().enumerate() {
                if !known.contains(&index) {
                    show.execute(params![task, folder, config, cleans, now])?;
                }
            }
            Ok(())
        })?;
        Ok(true)
    }

    /// Update the last-use time of the records that hits used, where the
    /// stored time is over an hour old.
    pub fn touch(&self, used: &[Used], now: i64) -> anyhow::Result<()> {
        if used.is_empty() {
            return Ok(());
        }
        let stale = now - seconds(LAST_USE_GRANULARITY);
        self.write(|tx| {
            let mut index = tx.prepare_cached(
                "UPDATE index_entries SET last_used = ?1
                 WHERE weak = ?2 AND selector = ?3 AND last_used < ?4",
            )?;
            let mut results = tx.prepare_cached(
                "UPDATE results SET last_used = ?1
                 WHERE trust = ?2 AND strong = ?3 AND envs = ?4 AND last_used < ?5",
            )?;
            for used in used {
                index.execute(params![
                    now,
                    used.weak.as_bytes(),
                    used.selector.as_bytes(),
                    stale
                ])?;
                results.execute(params![
                    now,
                    used.trust.as_column(),
                    used.strong.as_bytes(),
                    used.envs.as_bytes(),
                    stale
                ])?;
            }
            Ok(())
        })
    }

    /// Keep `summary` as the last run's summary of `worktree`.
    pub fn save_summary(&self, worktree: &str, summary: &[u8], now: i64) -> anyhow::Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO last_summaries (worktree, value, updated) VALUES (?1, ?2, ?3)
                 ON CONFLICT (worktree) DO UPDATE SET value = ?2, updated = ?3",
                params![worktree, summary, now],
            )?;
            Ok(())
        })
    }

    /// The summary of the last run in `worktree`.
    pub fn summary(&self, worktree: &str) -> anyhow::Result<Option<Vec<u8>>> {
        self.read(|conn| {
            conn.prepare_cached("SELECT value FROM last_summaries WHERE worktree = ?1")?
                .query_row([worktree], |row| row.get(0))
                .optional()
        })
    }

    /// Remove what passed `limits`, unless a run trimmed within the trim
    /// interval. `worktree_exists` says whether a worktree's folder is still
    /// there. Returns whether this call trimmed.
    ///
    /// The turn is claimed in the database first, so two runs that end
    /// together don't both trim. A result's row goes before its archive: a
    /// lookup that still finds the row finds the archive.
    pub fn trim(
        &self,
        now: i64,
        limits: &Limits,
        worktree_exists: impl Fn(&str) -> bool,
    ) -> anyhow::Result<bool> {
        let mut claimed = false;
        self.write(|tx| {
            let last: Option<i64> = tx
                .query_row("SELECT value FROM meta WHERE name = 'last_trim'", [], |row| row.get(0))
                .optional()?;
            if last.is_some_and(|last| now - last < seconds(limits.trim_interval)) {
                return Ok(());
            }
            tx.execute(
                "INSERT INTO meta (name, value) VALUES ('last_trim', ?1)
                 ON CONFLICT (name) DO UPDATE SET value = ?1",
                [now],
            )?;
            claimed = true;
            Ok(())
        })?;
        if !claimed {
            return Ok(false);
        }

        let worktrees: Vec<(Str, i64)> = self.read(|conn| {
            conn.prepare(
                "SELECT worktree, MAX(updated) FROM (
                    SELECT worktree, updated FROM last_runs
                    UNION ALL SELECT worktree, updated FROM config_outputs
                    UNION ALL SELECT worktree, updated FROM task_configs
                    UNION ALL SELECT worktree, updated FROM last_summaries
                 ) GROUP BY worktree",
            )?
            .query_map([], |row| Ok((Str::from(&*row.get::<_, Box<str>>(0)?), row.get(1)?)))?
            .collect()
        })?;
        let idle_before = now - seconds(limits.idle_worktree);
        let gone: Vec<Str> = worktrees
            .into_iter()
            .filter(|(worktree, last_run)| *last_run < idle_before || !worktree_exists(worktree))
            .map(|(worktree, _)| worktree)
            .collect();

        let mut archives: Vec<Str> = Vec::new();
        let unused_before = now - seconds(limits.record_age);
        self.write(|tx| {
            for worktree in &gone {
                tx.execute("DELETE FROM last_runs WHERE worktree = ?1", [worktree.as_str()])?;
                tx.execute("DELETE FROM config_outputs WHERE worktree = ?1", [worktree.as_str()])?;
                tx.execute("DELETE FROM task_configs WHERE worktree = ?1", [worktree.as_str()])?;
                tx.execute("DELETE FROM last_summaries WHERE worktree = ?1", [worktree.as_str()])?;
            }
            // What a configuration does in a folder belongs to no
            // worktree. Its next run next to a sibling's file there shows
            // it again.
            tx.execute("DELETE FROM folder_cleaning WHERE updated < ?1", [idle_before])?;
            archives = tx
                .prepare(
                    "DELETE FROM results
                     WHERE last_used < ?1 AND NOT EXISTS (
                        SELECT 1 FROM last_runs l
                        WHERE l.trust = results.trust AND l.strong = results.strong
                          AND l.envs = results.envs)
                     RETURNING archive",
                )?
                .query_map([unused_before], |row| row.get::<_, Option<Box<str>>>(0))?
                .filter_map(|archive| archive.map(|archive| archive.map(|name| Str::from(&*name))).transpose())
                .collect::<rusqlite::Result<_>>()?;
            tx.execute(
                "DELETE FROM index_entries
                 WHERE last_used < ?1 AND NOT EXISTS (
                    SELECT 1 FROM last_runs l
                    WHERE l.weak = index_entries.weak AND l.selector = index_entries.selector)",
                [unused_before],
            )?;
            // A selector has no last-use time. It goes when nothing names it,
            // so an index entry never points at a selector the store dropped.
            tx.execute(
                "DELETE FROM selectors
                 WHERE NOT EXISTS (SELECT 1 FROM index_entries i WHERE i.selector = selectors.digest)
                   AND NOT EXISTS (SELECT 1 FROM last_runs l WHERE l.selector = selectors.digest)",
                [],
            )?;
            Ok(())
        })?;
        for archive in &archives {
            let _ = std::fs::remove_file(self.dir.join(archive.as_str()).as_path());
        }
        self.remove_orphan_archives(limits.orphan_archive_age)?;
        tracing::debug!(
            worktrees = gone.len(),
            archives = archives.len(),
            "trimmed the local task cache"
        );
        Ok(true)
    }

    /// Remove the files under `archives` that no result names and that are
    /// older than `age`: archives whose run stopped before it recorded them,
    /// and downloads that never finished.
    fn remove_orphan_archives(&self, age: Duration) -> anyhow::Result<()> {
        let named: FxHashSet<Str> = self.read(|conn| {
            conn.prepare("SELECT archive FROM results WHERE archive IS NOT NULL")?
                .query_map([], |row| Ok(Str::from(&*row.get::<_, Box<str>>(0)?)))?
                .collect()
        })?;
        let archives = self.dir.join("archives");
        let Ok(folders) = std::fs::read_dir(archives.as_path()) else {
            return Ok(());
        };
        let old = |entry: &std::fs::DirEntry| {
            entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|elapsed| elapsed >= age)
        };
        for folder in folders.flatten() {
            let folder_name = folder.file_name();
            let Some(folder_name) = folder_name.to_str() else { continue };
            let Ok(files) = std::fs::read_dir(folder.path()) else {
                // A file directly under `archives`.
                if old(&folder) {
                    let _ = std::fs::remove_file(folder.path());
                }
                continue;
            };
            for file in files.flatten() {
                let file_name = file.file_name();
                let Some(file_name) = file_name.to_str() else { continue };
                let name = vt_str::format!("archives/{folder_name}/{file_name}");
                if !named.contains(&name) && old(&file) {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn temp_store() -> (TempDir, LocalStore) {
        let tmp = TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let store = LocalStore::open(&dir).unwrap();
        (tmp, store)
    }

    fn digest(byte: u8) -> Digest {
        Digest::from_slice(&[byte; Digest::LEN]).unwrap()
    }

    /// The digest of the envs of the tests' results, unless a test names
    /// another.
    const ENVS: Digest = Digest::from_array([0xee; Digest::LEN]);
    const DEV: Digest = Digest::from_array([0xd0; Digest::LEN]);
    const PROD: Digest = Digest::from_array([0xd1; Digest::LEN]);

    fn record<'a>(
        worktree: &'a str,
        weak: &'a Digest,
        selector: &'a Digest,
        strong: &'a Digest,
        archive: Option<&'a str>,
    ) -> Record<'a> {
        Record {
            worktree,
            task: b"task",
            key: b"key",
            weak,
            selector_digest: selector,
            selector: Some(b"selector"),
            trust: TrustClass::Shared,
            strong,
            envs: &ENVS,
            value: b"value",
            archive,
        }
    }

    /// The result the store holds for `strong` and [`ENVS`] in the class
    /// `trust`.
    fn result(store: &LocalStore, trust: TrustClass, strong: &Digest) -> Option<Vec<u8>> {
        store.result(trust, strong, &ENVS).unwrap()
    }

    const DAY: i64 = 24 * 60 * 60;

    #[test]
    fn reopening_keeps_records() {
        let (tmp, store) = temp_store();
        let (weak, selector, strong) = (digest(1), digest(2), digest(3));
        store.record(&record("/w", &weak, &selector, &strong, None), 100).unwrap();
        drop(store);

        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let store = LocalStore::open(&dir).unwrap();
        assert_eq!(result(&store, TrustClass::Shared, &strong).as_deref(), Some(&b"value"[..]));
        assert_eq!(result(&store, TrustClass::Protected, &strong), None);
    }

    /// Two input states of one task keep two results, and both selectors
    /// stay in the index.
    #[test]
    fn states_of_one_task_coexist() {
        let (_tmp, store) = temp_store();
        let weak = digest(1);
        store.record(&record("/w", &weak, &digest(2), &digest(3), None), 100).unwrap();
        store.record(&record("/w", &weak, &digest(4), &digest(5), None), 200).unwrap();
        assert!(result(&store, TrustClass::Shared, &digest(3)).is_some());
        assert!(result(&store, TrustClass::Shared, &digest(5)).is_some());
        let candidates = store.candidates(&weak, "/w", b"task", 8).unwrap();
        assert_eq!(
            candidates.iter().map(|candidate| candidate.digest).collect::<Vec<_>>(),
            [digest(4), digest(2)]
        );
    }

    /// The envs a task's tools asked for are in no fingerprint, so one strong
    /// fingerprint holds a result for each state of them, the most recently
    /// used first.
    #[test]
    fn env_states_of_one_fingerprint_coexist() {
        let (_tmp, store) = temp_store();
        let (weak, selector, strong) = (digest(1), digest(2), digest(3));
        let base = record("/w", &weak, &selector, &strong, None);
        store.record(&Record { envs: &DEV, value: b"dev", ..base }, 100).unwrap();
        store.record(&Record { envs: &PROD, value: b"prod", ..base }, 200).unwrap();

        let values = |limit| -> Vec<Vec<u8>> {
            let results = store.results(TrustClass::Shared, &strong, limit).unwrap();
            results.into_iter().map(|result| result.value).collect()
        };
        assert_eq!(values(8), [b"prod".to_vec(), b"dev".to_vec()]);
        assert_eq!(values(1), [b"prod".to_vec()]);
        assert!(store.results(TrustClass::Protected, &strong, 8).unwrap().is_empty());
        assert_eq!(
            store.result(TrustClass::Shared, &strong, &DEV).unwrap().as_deref(),
            Some(&b"dev"[..])
        );

        // A hit on the older state makes it the first to try, and the
        // worktree's last run.
        let used = Used { weak, selector, trust: TrustClass::Shared, strong, envs: DEV };
        store.touch(&[used], 2 * 3600).unwrap();
        assert_eq!(values(8), [b"dev".to_vec(), b"prod".to_vec()]);
        store.set_last_run("/w", b"task", b"key", &used, 2 * 3600).unwrap();
        assert_eq!(store.last_run("/w", b"task").unwrap().unwrap().envs, DEV);

        // Removing one state leaves the other.
        store.remove_result(TrustClass::Shared, &strong, &DEV).unwrap();
        assert_eq!(values(8), [b"prod".to_vec()]);
    }

    /// A task without inference records no selector and no index entry: a
    /// lookup tries its one selector, the empty one, without the index.
    #[test]
    fn a_record_without_a_selector_adds_no_index_entry() {
        let (_tmp, store) = temp_store();
        let (weak, selector, strong) = (digest(1), digest(2), digest(3));
        let without_index =
            Record { selector: None, ..record("/w", &weak, &selector, &strong, None) };
        store.record(&without_index, 100).unwrap();
        assert!(result(&store, TrustClass::Shared, &strong).is_some());
        assert!(store.candidates(&weak, "/w", b"task", 8).unwrap().is_empty());
        assert_eq!(store.selector(&selector).unwrap(), None);
        assert_eq!(store.last_run("/w", b"task").unwrap().unwrap().strong, strong);
    }

    /// The selector of the worktree's own last run comes first, ahead of one
    /// another worktree used more recently.
    #[test]
    fn candidates_start_with_the_worktrees_last_run() {
        let (_tmp, store) = temp_store();
        let weak = digest(1);
        store.record(&record("/a", &weak, &digest(2), &digest(3), None), 100).unwrap();
        store.record(&record("/b", &weak, &digest(4), &digest(5), None), 200).unwrap();
        let first = |worktree| store.candidates(&weak, worktree, b"task", 8).unwrap()[0].digest;
        assert_eq!(first("/a"), digest(2));
        assert_eq!(first("/b"), digest(4));
        assert_eq!(first("/c"), digest(4));
        assert_eq!(store.candidates(&weak, "/a", b"task", 1).unwrap().len(), 1);
    }

    #[test]
    fn last_run_follows_hits() {
        let (_tmp, store) = temp_store();
        let weak = digest(1);
        store.record(&record("/w", &weak, &digest(2), &digest(3), None), 100).unwrap();
        assert!(store.last_run("/other", b"task").unwrap().is_none());
        let used = Used {
            weak,
            selector: digest(4),
            trust: TrustClass::Protected,
            strong: digest(5),
            envs: ENVS,
        };
        store.set_last_run("/w", b"task", b"key2", &used, 200).unwrap();
        let last = store.last_run("/w", b"task").unwrap().unwrap();
        assert_eq!(
            (last.key.as_slice(), last.selector, last.trust, last.strong),
            (&b"key2"[..], digest(4), TrustClass::Protected, digest(5))
        );
    }

    #[test]
    fn summaries_are_kept_per_worktree() {
        let (_tmp, store) = temp_store();
        store.save_summary("/a", b"one", 1).unwrap();
        store.save_summary("/b", b"two", 1).unwrap();
        store.save_summary("/a", b"three", 2).unwrap();
        assert_eq!(store.summary("/a").unwrap().as_deref(), Some(&b"three"[..]));
        assert_eq!(store.summary("/b").unwrap().as_deref(), Some(&b"two"[..]));
        assert_eq!(store.summary("/c").unwrap(), None);
    }

    /// A file that isn't a database is replaced with an empty store, and its
    /// archives go with it.
    #[test]
    fn a_damaged_database_starts_empty() {
        let tmp = TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        std::fs::write(dir.join("cache.db").as_path(), vec![0x5a; 4096]).unwrap();
        std::fs::create_dir_all(dir.join("archives/ab").as_path()).unwrap();
        std::fs::write(dir.join("archives/ab/old.tar.zst").as_path(), b"archive").unwrap();

        let store = LocalStore::open(&dir).unwrap();
        assert_eq!(result(&store, TrustClass::Shared, &digest(3)), None);
        assert!(!dir.join("archives").as_path().exists());
        store.record(&record("/w", &digest(1), &digest(2), &digest(3), None), 100).unwrap();
        assert!(result(&store, TrustClass::Shared, &digest(3)).is_some());
    }

    fn write_archive(store: &LocalStore, name: &str) {
        let path = store.dir().join(name);
        std::fs::create_dir_all(path.parent().unwrap().as_path()).unwrap();
        std::fs::write(path.as_path(), b"archive").unwrap();
    }

    /// Records unused for the record age go with their archives, except
    /// those a worktree's last run names. A selector goes once nothing names
    /// it.
    #[test]
    fn trim_removes_what_nobody_used() {
        let (_tmp, store) = temp_store();
        let weak = digest(1);
        // The first state of the task, then the worktree's last run.
        store
            .record(
                &record("/w", &weak, &digest(2), &digest(3), Some("archives/aa/old.tar.zst")),
                0,
            )
            .unwrap();
        store
            .record(
                &record("/w", &weak, &digest(4), &digest(5), Some("archives/bb/last.tar.zst")),
                10,
            )
            .unwrap();
        write_archive(&store, "archives/aa/old.tar.zst");
        write_archive(&store, "archives/bb/last.tar.zst");

        let limits = Limits { orphan_archive_age: Duration::from_secs(3600), ..Limits::DEFAULT };
        assert!(store.trim(8 * DAY, &limits, |_| true).unwrap());

        assert_eq!(result(&store, TrustClass::Shared, &digest(3)), None);
        assert!(result(&store, TrustClass::Shared, &digest(5)).is_some());
        assert!(!store.dir().join("archives/aa/old.tar.zst").as_path().exists());
        assert!(store.dir().join("archives/bb/last.tar.zst").as_path().exists());
        assert_eq!(store.selector(&digest(2)).unwrap(), None);
        assert!(store.selector(&digest(4)).unwrap().is_some());
        let candidates = store.candidates(&weak, "/w", b"task", 8).unwrap();
        assert_eq!(candidates.len(), 1);
    }

    #[test]
    fn trim_runs_once_per_interval() {
        let (_tmp, store) = temp_store();
        assert!(store.trim(0, &Limits::DEFAULT, |_| true).unwrap());
        assert!(!store.trim(DAY - 1, &Limits::DEFAULT, |_| true).unwrap());
        assert!(store.trim(DAY, &Limits::DEFAULT, |_| true).unwrap());
    }

    /// A worktree whose folder is gone loses its last runs at once, and an
    /// idle one after the idle limit. Their records then age like any other.
    #[test]
    fn trim_forgets_gone_and_idle_worktrees() {
        let (_tmp, store) = temp_store();
        store.record(&record("/gone", &digest(1), &digest(2), &digest(3), None), 0).unwrap();
        store.record(&record("/idle", &digest(4), &digest(5), &digest(6), None), 0).unwrap();
        store.record(&record("/live", &digest(7), &digest(8), &digest(9), None), 31 * DAY).unwrap();
        store.save_summary("/gone", b"summary", 0).unwrap();

        assert!(store.trim(31 * DAY, &Limits::DEFAULT, |worktree| worktree != "/gone").unwrap());

        assert!(store.last_run("/gone", b"task").unwrap().is_none());
        assert_eq!(store.summary("/gone").unwrap(), None);
        assert!(store.last_run("/idle", b"task").unwrap().is_none());
        assert!(store.last_run("/live", b"task").unwrap().is_some());
        assert_eq!(result(&store, TrustClass::Shared, &digest(3)), None);
        assert_eq!(result(&store, TrustClass::Shared, &digest(6)), None);
        assert!(result(&store, TrustClass::Shared, &digest(9)).is_some());
    }

    /// What a run or a hit of the configuration `config` under `b"task"`
    /// left in `worktree`.
    fn outputs<'a>(
        worktree: &'a str,
        config: &'a Digest,
        files: Option<&'a [u8]>,
        seen: &'a [(&'a str, bool)],
    ) -> OutputsRecord<'a> {
        OutputsRecord { worktree, task: b"task", config, files, seen }
    }

    /// When the store wrote the one row that `table` holds for `config`.
    fn updated(store: &LocalStore, table: &str, config: &Digest) -> i64 {
        let query = vt_str::format!("SELECT updated FROM {table} WHERE config = ?1");
        store.conn().query_one(&query, [config.as_bytes()], |row| row.get(0)).unwrap()
    }

    /// A configuration's files are kept for its worktree, and written only
    /// when they change.
    #[test]
    fn config_outputs_round_trip() {
        let (_tmp, store) = temp_store();
        let (client, server) = (digest(1), digest(2));
        assert_eq!(store.config_outputs("/w", &client).unwrap(), None);
        assert!(store.record_outputs(&outputs("/w", &client, Some(b"files"), &[]), 10).unwrap());
        assert_eq!(store.config_outputs("/w", &client).unwrap().as_deref(), Some(&b"files"[..]));
        assert_eq!(store.config_outputs("/other", &client).unwrap(), None);
        assert_eq!(store.config_outputs("/w", &server).unwrap(), None);

        assert!(!store.record_outputs(&outputs("/w", &client, Some(b"files"), &[]), 20).unwrap());
        assert_eq!(updated(&store, "config_outputs", &client), 10);
        assert!(store.record_outputs(&outputs("/w", &client, Some(b"more"), &[]), 30).unwrap());
        assert_eq!(store.config_outputs("/w", &client).unwrap().as_deref(), Some(&b"more"[..]));
        assert_eq!(updated(&store, "config_outputs", &client), 30);
        // The task's link to the configuration stays as first written.
        assert_eq!(updated(&store, "task_configs", &client), 10);

        assert!(store.record_outputs(&outputs("/w", &client, None, &[]), 40).unwrap());
        assert_eq!(store.config_outputs("/w", &client).unwrap(), None);
        assert!(!store.record_outputs(&outputs("/w", &client, None, &[]), 50).unwrap());
    }

    /// A task lists the configurations it ran or hit under that own files.
    /// Two tasks with one configuration share its files.
    #[test]
    fn a_task_lists_the_outputs_of_its_configurations() {
        let (_tmp, store) = temp_store();
        let (client, server, noop) = (digest(1), digest(2), digest(3));
        store.record_outputs(&outputs("/w", &server, Some(b"server"), &[]), 10).unwrap();
        store.record_outputs(&outputs("/w", &client, Some(b"client"), &[]), 10).unwrap();
        // A configuration that owns nothing is linked, and not listed.
        assert!(store.record_outputs(&outputs("/w", &noop, None, &[]), 10).unwrap());
        assert!(!store.record_outputs(&outputs("/w", &noop, None, &[]), 20).unwrap());
        assert_eq!(
            store.task_outputs("/w", b"task").unwrap(),
            [(client, b"client".to_vec()), (server, b"server".to_vec())]
        );
        assert!(store.task_outputs("/other", b"task").unwrap().is_empty());
        assert!(store.task_outputs("/w", b"rebuild").unwrap().is_empty());

        // Another task runs under `client` and leaves its files as they are:
        // the store links it, and both tasks read the same files.
        let rebuild =
            OutputsRecord { task: b"rebuild", ..outputs("/w", &client, Some(b"client"), &[]) };
        assert!(store.record_outputs(&rebuild, 30).unwrap());
        assert_eq!(updated(&store, "config_outputs", &client), 10);
        assert_eq!(store.task_outputs("/w", b"rebuild").unwrap(), [(client, b"client".to_vec())]);
        let changed = OutputsRecord { files: Some(b"changed"), ..rebuild };
        assert!(store.record_outputs(&changed, 40).unwrap());
        assert_eq!(store.task_outputs("/w", b"task").unwrap()[0], (client, b"changed".to_vec()));
    }

    const CLEANS: bool = true;
    const SPARES: bool = false;

    /// A hit of a configuration cleans the folders that its last run next
    /// to a sibling's files cleaned. Where no run showed what it does, it
    /// cleans the folders that a run of another configuration cleans. It
    /// never cleans a folder that its last run spared.
    #[test]
    fn a_hit_cleans_what_its_run_or_a_siblings_run_cleaned() {
        let (_tmp, store) = temp_store();
        let (a, b, c, d) = (digest(1), digest(2), digest(3), digest(4));
        let cleaned = |config| store.cleaned_folders(b"task", config).unwrap();
        // The run of `b` emptied `out`, and left a file in `flat`.
        let seen = [("out", CLEANS), ("flat", SPARES)];
        assert!(store.record_outputs(&outputs("/w", &b, Some(b"b"), &seen), 10).unwrap());
        assert_eq!(cleaned(&b), ["out"]);
        // No run showed what `a` and `c` do: each is taken to do in `out`
        // what `b` does. Nobody cleans `flat`.
        assert_eq!(cleaned(&a), ["out"]);
        assert_eq!(cleaned(&c), ["out"]);

        // The run of `c` left a file in `out`, and emptied `out/assets`.
        let seen = [("out", SPARES), ("out/assets", CLEANS)];
        assert!(store.record_outputs(&outputs("/w", &c, Some(b"c"), &seen), 20).unwrap());
        assert_eq!(cleaned(&c), ["out/assets"]);
        assert_eq!(cleaned(&a), ["out", "out/assets"]);
        assert_eq!(cleaned(&b), ["out", "out/assets"]);
        // The run of `d` left a file in each: `d` cleans neither.
        let seen = [("out", SPARES), ("out/assets", SPARES)];
        assert!(store.record_outputs(&outputs("/w", &d, None, &seen), 20).unwrap());
        assert!(cleaned(&d).is_empty());

        // Another task with the same configurations has nothing to go by.
        assert!(store.cleaned_folders(b"other", &a).unwrap().is_empty());
    }

    /// What the last run did in a folder replaces what an earlier one did.
    /// A run that tells nothing about a folder leaves what is stored.
    #[test]
    fn the_latest_run_replaces_what_an_earlier_one_showed() {
        let (_tmp, store) = temp_store();
        let (a, b) = (digest(1), digest(2));
        let cleaned = |config| store.cleaned_folders(b"task", config).unwrap();
        store.record_outputs(&outputs("/w", &b, None, &[("out", CLEANS)]), 10).unwrap();
        assert_eq!((cleaned(&a), cleaned(&b)), (vec![Str::from("out")], vec![Str::from("out")]));
        // A run of `b` that wrote every file there again tells nothing.
        assert!(!store.record_outputs(&outputs("/w", &b, None, &[]), 20).unwrap());
        assert_eq!(cleaned(&b), ["out"]);

        assert!(store.record_outputs(&outputs("/w", &b, None, &[("out", SPARES)]), 30).unwrap());
        assert!(cleaned(&a).is_empty());
        assert!(cleaned(&b).is_empty());
        assert!(store.record_outputs(&outputs("/w", &b, None, &[("out", CLEANS)]), 40).unwrap());
        assert_eq!(cleaned(&b), ["out"]);
        let rows: i64 = store
            .conn()
            .query_one("SELECT COUNT(*) FROM folder_cleaning", (), |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    /// What the runs of one worktree showed holds for every worktree of the
    /// store, while the files and the task's configurations stay those of
    /// each worktree.
    #[test]
    fn what_a_run_showed_holds_for_every_worktree() {
        let (_tmp, store) = temp_store();
        let (a, b) = (digest(1), digest(2));
        store.record_outputs(&outputs("/first", &a, Some(b"a"), &[]), 10).unwrap();
        let seen = [("out", CLEANS)];
        store.record_outputs(&outputs("/first", &b, Some(b"b"), &seen), 10).unwrap();
        // A hit of `a` in a second worktree.
        store.record_outputs(&outputs("/second", &a, Some(b"a"), &[]), 20).unwrap();
        assert_eq!(store.task_outputs("/second", b"task").unwrap(), [(a, b"a".to_vec())]);
        assert_eq!(store.cleaned_folders(b"task", &b).unwrap(), ["out"]);
    }

    /// What a run showed again within the hour keeps its time, and so
    /// writes nothing. A later run refreshes it.
    #[test]
    fn a_run_refreshes_what_it_shows_again() {
        let (_tmp, store) = temp_store();
        let (a, b) = (digest(1), digest(2));
        let hour = seconds(LAST_USE_GRANULARITY);
        let seen = [("out", CLEANS)];
        assert!(store.record_outputs(&outputs("/w", &b, Some(b"b"), &seen), 10).unwrap());
        assert!(!store.record_outputs(&outputs("/w", &b, Some(b"b"), &seen), 20).unwrap());
        assert!(!store.record_outputs(&outputs("/w", &b, Some(b"b"), &[]), 20).unwrap());
        assert_eq!(updated(&store, "folder_cleaning", &b), 10);
        // The same over an hour later, and a first run of `a`.
        let later = 10 + hour + 1;
        assert!(store.record_outputs(&outputs("/w", &b, Some(b"b"), &seen), later).unwrap());
        assert!(store.record_outputs(&outputs("/w", &a, None, &seen), later + 5).unwrap());
        assert_eq!(updated(&store, "folder_cleaning", &b), later);
        assert_eq!(updated(&store, "folder_cleaning", &a), later + 5);
    }

    /// What a worktree's configurations own goes with its last runs, and so
    /// do its tasks' links to them. Each keeps a worktree from being idle by
    /// itself, as when every run of its tasks failed. What a configuration
    /// does in a folder belongs to no worktree: it goes once no run showed
    /// it for as long as a worktree may be idle.
    #[test]
    fn trim_forgets_the_outputs_of_gone_and_idle_worktrees() {
        let (_tmp, store) = temp_store();
        let (a, b, c) = (digest(1), digest(2), digest(3));
        let run = |worktree, now| {
            store.record_outputs(&outputs(worktree, &a, Some(b"a"), &[]), now).unwrap();
            store.record_outputs(&outputs(worktree, &b, Some(b"b"), &[]), now).unwrap();
        };
        run("/gone", 31 * DAY);
        run("/idle", 0);
        run("/live", 31 * DAY);
        // A worktree whose runs left no files: only the link is recent.
        store.record_outputs(&outputs("/linked", &a, None, &[]), 31 * DAY).unwrap();
        // The run of `b` cleaned `out` long ago, and the run of `c` cleaned
        // `out/assets` lately, both in the worktree that is gone.
        let seen = [("out", CLEANS)];
        store.record_outputs(&outputs("/gone", &b, Some(b"b"), &seen), 0).unwrap();
        let seen = [("out/assets", CLEANS)];
        store.record_outputs(&outputs("/gone", &c, None, &seen), 31 * DAY).unwrap();

        assert!(store.trim(31 * DAY, &Limits::DEFAULT, |worktree| worktree != "/gone").unwrap());

        for worktree in ["/gone", "/idle"] {
            assert_eq!(store.config_outputs(worktree, &a).unwrap(), None);
            assert!(store.task_outputs(worktree, b"task").unwrap().is_empty());
        }
        assert_eq!(store.task_outputs("/live", b"task").unwrap().len(), 2);
        assert_eq!(store.cleaned_folders(b"task", &a).unwrap(), ["out/assets"]);
        let rows = |table: &str| -> i64 {
            let query = vt_str::format!("SELECT COUNT(*) FROM {table}");
            store.conn().query_one(&query, (), |row| row.get(0)).unwrap()
        };
        assert_eq!(rows("config_outputs"), 2);
        assert_eq!(rows("task_configs"), 3);
        assert_eq!(rows("folder_cleaning"), 1);
    }

    /// An archive no result names goes once it's old enough, and a fresh one
    /// stays: its run may be about to record it.
    #[test]
    fn trim_removes_old_orphan_archives() {
        let (_tmp, store) = temp_store();
        write_archive(&store, "archives/cc/orphan.tar.zst");
        let limits = Limits { orphan_archive_age: Duration::from_secs(3600), ..Limits::DEFAULT };
        assert!(store.trim(0, &limits, |_| true).unwrap());
        assert!(store.dir().join("archives/cc/orphan.tar.zst").as_path().exists());

        let limits = Limits { orphan_archive_age: Duration::ZERO, ..Limits::DEFAULT };
        assert!(store.trim(2 * DAY, &limits, |_| true).unwrap());
        assert!(!store.dir().join("archives/cc/orphan.tar.zst").as_path().exists());
    }

    /// A hit rewrites a last-use time only once it's over an hour old.
    #[test]
    fn touch_updates_stale_last_use_times() {
        let (_tmp, store) = temp_store();
        let (weak, selector, strong) = (digest(1), digest(2), digest(3));
        store.record(&record("/w", &weak, &selector, &strong, None), 0).unwrap();
        let used = Used { weak, selector, trust: TrustClass::Shared, strong, envs: ENVS };
        let last_used = |store: &LocalStore| -> i64 {
            store.conn().query_one("SELECT last_used FROM results", (), |row| row.get(0)).unwrap()
        };
        store.touch(&[used], 60).unwrap();
        assert_eq!(last_used(&store), 0);
        store.touch(&[used], 2 * 3600).unwrap();
        assert_eq!(last_used(&store), 2 * 3600);
    }

    /// `synchronous` is `NORMAL` only when the database is in WAL mode (see `enable_wal` for why).
    #[test]
    fn sync_is_relaxed_only_in_wal_mode() {
        let (_tmp, store) = temp_store();
        let (mode, sync): (Box<str>, _) = {
            let conn = store.conn();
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
