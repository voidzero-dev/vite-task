//! The local store: two SQLite databases and one folder of output archives,
//! shared by every worktree that names the same folders.
//!
//! The results database, `cache.db`, is in the folder that the cache version
//! names, next to the archives:
//!
//! | Table            | Key                                           | Value                                   |
//! | ---------------- | --------------------------------------------- | --------------------------------------- |
//! | `index_entries`  | Weak fingerprint, selector digest             | Created and last-used times             |
//! | `selectors`      | Selector digest                               | The compressed selector                 |
//! | `results`        | Trust class, strong fingerprint, envs' digest | The result, created and last-used times |
//! | `last_runs`      | Worktree, task identity                       | The run's key, selector and result      |
//! | `last_summaries` | Worktree                                      | The last run's summary                  |
//!
//! The records database, `worktrees.db`, is in the folder that the records
//! version names (see `super::owned::WORKTREE_RECORDS_VERSION`). It holds
//! what `super::owned` describes:
//!
//! | Table            | Key                                    | Value                                   |
//! | ---------------- | -------------------------------------- | --------------------------------------- |
//! | `config_outputs` | Worktree, configuration                | The files its runs and hits put there   |
//! | `task_configs`   | Worktree, task identity, configuration | When the task first ran or hit under it |
//! | `worktrees`      | Worktree                               | When a run last used it                 |
//!
//! A row of the records database describes a worktree and names no result,
//! and each use checks each file it lists. So the records outlive the
//! results: `vp cache clean` and a new cache version leave them. Each
//! database is opened, read, written and trimmed by itself, and one that is
//! damaged starts empty without the other.
//!
//! Records hold paths relative to the workspace root, so one worktree's
//! records fit another's. A worktree is named by its workspace root's path. A
//! configuration is named by `super::model::configuration`.
//!
//! A strong fingerprint holds one result for each state of the envs the
//! task's tools asked for: those envs are in no fingerprint, and a lookup
//! takes the first result whose envs match the current ones.

use std::{
    fs::File,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context as _;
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
    /// A worktree's last runs, summary and records of owned outputs go this
    /// long after its last run.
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
    pub trust: &'a TrustClass,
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
}

/// A record a hit used.
#[derive(Debug, Clone)]
pub struct Used {
    pub weak: Digest,
    pub selector: Digest,
    pub trust: TrustClass,
    pub strong: Digest,
    /// The digest of the envs that the tools of the result's run asked for.
    pub envs: Digest,
}

/// What tells the store's two databases apart.
#[derive(Debug)]
struct Kind {
    /// What the logs call the database.
    name: &'static str,
    /// The database's file in its folder.
    file: &'static str,
    schema: &'static str,
    /// The folder next to the database whose files its rows name. It goes
    /// with a damaged database.
    files: Option<&'static str>,
}

const RESULTS: Kind = Kind {
    name: "results",
    file: "cache.db",
    schema: "
        CREATE TABLE IF NOT EXISTS index_entries (
            weak BLOB NOT NULL,
            selector BLOB NOT NULL,
            created INTEGER NOT NULL,
            last_used INTEGER NOT NULL,
            PRIMARY KEY (weak, selector)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS selectors (digest BLOB PRIMARY KEY, value BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS results (
            trust TEXT NOT NULL,
            strong BLOB NOT NULL,
            envs BLOB NOT NULL,
            value BLOB NOT NULL,
            archive TEXT,
            created INTEGER NOT NULL,
            last_used INTEGER NOT NULL,
            PRIMARY KEY (strong, trust, envs)
        );
        CREATE TABLE IF NOT EXISTS last_runs (
            worktree TEXT NOT NULL,
            task BLOB NOT NULL,
            key BLOB NOT NULL,
            weak BLOB NOT NULL,
            selector BLOB NOT NULL,
            trust TEXT NOT NULL,
            strong BLOB NOT NULL,
            envs BLOB NOT NULL,
            updated INTEGER NOT NULL,
            PRIMARY KEY (worktree, task)
        );
        CREATE TABLE IF NOT EXISTS last_summaries (
            worktree TEXT PRIMARY KEY,
            value BLOB NOT NULL,
            updated INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
    ",
    files: Some("archives"),
};

const RECORDS: Kind = Kind {
    name: "worktree records",
    file: "worktrees.db",
    schema: "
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
        CREATE TABLE IF NOT EXISTS worktrees (
            worktree TEXT PRIMARY KEY,
            last_used INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
    ",
    files: None,
};

/// One of the store's databases, in a folder of its own.
#[derive(Debug)]
struct Database {
    conn: Mutex<Connection>,
    /// The folder that holds the database.
    dir: AbsolutePathBuf,
    kind: &'static Kind,
}

#[derive(Debug)]
pub struct LocalStore {
    /// The results, with the output archives in the database's folder.
    results: Database,
    /// What `super::owned` describes.
    records: Database,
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
    TrustClass::from_name(row.get_ref(index)?.as_str()?).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            "not a trust class".into(),
        )
    })
}

/// Whether a trim of the database behind `conn` is due at `now`: none ran
/// within the trim interval.
fn trim_is_due(conn: &Connection, now: i64, limits: &Limits) -> rusqlite::Result<bool> {
    let last: Option<i64> = conn
        .prepare_cached("SELECT value FROM meta WHERE name = 'last_trim'")?
        .query_row([], |row| row.get(0))
        .optional()?;
    Ok(last.is_none_or(|last| now - last >= seconds(limits.trim_interval)))
}

/// Take the turn to trim the database of `tx` at `now`, if a trim is due.
/// Returns whether the caller got it.
fn claim_trim(tx: &rusqlite::Transaction<'_>, now: i64, limits: &Limits) -> rusqlite::Result<bool> {
    if !trim_is_due(tx, now, limits)? {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO meta (name, value) VALUES ('last_trim', ?1)
         ON CONFLICT (name) DO UPDATE SET value = ?1",
        [now],
    )?;
    Ok(true)
}

impl Database {
    /// Open the database of `kind` in `dir`, creating the folder and the
    /// database if they're missing. A database SQLite reports as damaged is
    /// deleted with the files its rows name, and starts empty.
    fn open(dir: &AbsolutePath, kind: &'static Kind) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        // A file lock keeps processes that start together from initializing
        // the database at once. It's released when `lock_file` is dropped.
        let lock_file = File::create(dir.join("db_open.lock").as_path())?;
        lock_file.lock()?;
        let conn = match Self::connect(dir, kind) {
            Err(err) if is_damaged(&err) => {
                let database = kind.name;
                tracing::warn!(
                    ?err,
                    database,
                    "the task cache database is damaged, starting empty"
                );
                Self::remove_contents(dir, kind);
                Self::connect(dir, kind)?
            }
            connected => connected?,
        };
        Ok(Self { conn: Mutex::new(conn), dir: dir.to_absolute_path_buf(), kind })
    }

    fn connect(dir: &AbsolutePath, kind: &Kind) -> rusqlite::Result<Connection> {
        let conn = Connection::open(dir.join(kind.file).as_path())?;
        enable_wal(&conn)?;
        // The database's version is in the folder's name, so a database here
        // has the current tables or none. On an existing database the
        // creates are schema lookups that write nothing.
        conn.execute_batch(kind.schema)?;
        Ok(conn)
    }

    /// Remove the database and the files its rows name, leaving the folder.
    fn remove_contents(dir: &AbsolutePath, kind: &Kind) {
        for suffix in ["", "-wal", "-shm"] {
            let name = vt_str::format!("{}{suffix}", kind.file);
            let _ = std::fs::remove_file(dir.join(name.as_str()).as_path());
        }
        if let Some(files) = kind.files {
            let _ = std::fs::remove_dir_all(dir.join(files).as_path());
        }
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
                let database = self.kind.name;
                tracing::warn!(?err, database, "dropped a task cache write: the database is busy");
                Ok(())
            }
            Err(err) if is_damaged(&err) => self.start_empty(&mut conn, &err),
            done => Ok(done?),
        }
    }

    fn start_empty(&self, conn: &mut Connection, err: &rusqlite::Error) -> anyhow::Result<()> {
        let database = self.kind.name;
        tracing::warn!(?err, database, "the task cache database is damaged, starting empty");
        // Close the damaged database before its files go.
        *conn = Connection::open_in_memory()?;
        Self::remove_contents(&self.dir, self.kind);
        *conn = Self::connect(&self.dir, self.kind)?;
        Ok(())
    }
}

impl LocalStore {
    /// Open the store: the results in `dir` and the worktree records in
    /// `records_dir`, creating the folders and the databases that are
    /// missing. A database SQLite reports as damaged starts empty: the
    /// results' goes with its archives, and neither takes the other along.
    ///
    /// # Errors
    ///
    /// Returns an error if a folder can't be created or written, or a
    /// database can't be opened.
    pub fn open(dir: &AbsolutePath, records_dir: &AbsolutePath) -> anyhow::Result<Self> {
        let results = Database::open(dir, &RESULTS)?;
        let records = Database::open(records_dir, &RECORDS).with_context(|| {
            vt_str::format!("the worktree records at {}", records_dir.as_path().display())
        })?;
        Ok(Self { results, records })
    }

    /// The folder that holds the results database and the output archives.
    pub fn dir(&self) -> &AbsolutePath {
        &self.results.dir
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
        self.results.read(|conn| {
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
        self.results.read(|conn| {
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
        trust: &TrustClass,
        strong: &Digest,
        limit: usize,
    ) -> anyhow::Result<Vec<StoredResult>> {
        self.results.read(|conn| {
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            conn.prepare_cached(
                "SELECT envs, value FROM results WHERE strong = ?2 AND trust = ?1
                 ORDER BY last_used DESC, created DESC, envs
                 LIMIT ?3",
            )?
            .query_map(params![trust.name().as_str(), strong.as_bytes(), limit], |row| {
                Ok(StoredResult { envs: digest_column(row, 0)?, value: row.get(1)? })
            })?
            .collect()
        })
    }

    /// The encoded result that a run of the class `trust` stored for `strong`
    /// when its tools got the envs that `envs` digests.
    pub fn result(
        &self,
        trust: &TrustClass,
        strong: &Digest,
        envs: &Digest,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        self.results.read(|conn| {
            conn.prepare_cached(
                "SELECT value FROM results WHERE strong = ?2 AND trust = ?1 AND envs = ?3",
            )?
            .query_row(params![trust.name().as_str(), strong.as_bytes(), envs.as_bytes()], |row| {
                row.get(0)
            })
            .optional()
        })
    }

    /// Forget a result whose archive is gone. The row goes, and the archive
    /// with it if a file is still there.
    pub fn remove_result(
        &self,
        trust: &TrustClass,
        strong: &Digest,
        envs: &Digest,
    ) -> anyhow::Result<()> {
        let mut archive: Option<Str> = None;
        self.results.write(|tx| {
            archive = tx
                .prepare_cached(
                    "DELETE FROM results WHERE strong = ?2 AND trust = ?1 AND envs = ?3
                     RETURNING archive",
                )?
                .query_row(
                    params![trust.name().as_str(), strong.as_bytes(), envs.as_bytes()],
                    |row| row.get::<_, Option<Box<str>>>(0),
                )
                .optional()?
                .flatten()
                .map(|archive| Str::from(&*archive));
            Ok(())
        })?;
        if let Some(archive) = archive {
            let _ = std::fs::remove_file(self.results.dir.join(archive.as_str()).as_path());
        }
        Ok(())
    }

    /// This worktree's last run of `task`.
    pub fn last_run(&self, worktree: &str, task: &[u8]) -> anyhow::Result<Option<LastRun>> {
        self.results.read(|conn| {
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
        self.results.write(|tx| {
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
                 ON CONFLICT (strong, trust, envs)
                 DO UPDATE SET value = ?4, archive = ?5, last_used = ?6",
            )?
            .execute(params![
                record.trust.name().as_str(),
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
                    trust: record.trust.clone(),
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
        self.results.write(|tx| {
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
            used.trust.name().as_str(),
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
        self.results.write(|tx| Self::upsert_last_run(tx, worktree, task, key, used, now))
    }

    /// The encoded files that the configuration `config` owns in `worktree`
    /// (see `super::owned`), if it owns any.
    pub fn config_outputs(
        &self,
        worktree: &str,
        config: &Digest,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        self.records.read(|conn| {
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
        self.records.read(|conn| {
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

    /// Record what a run or a hit of a configuration left in a worktree:
    /// that the task ran or hit under the configuration, and the files the
    /// configuration owns now. One transaction holds both, with the row
    /// that says a run used the worktree. Returns whether that changed what
    /// the store holds: what is already there isn't written again.
    pub fn record_outputs(&self, outputs: &OutputsRecord<'_>, now: i64) -> anyhow::Result<bool> {
        let OutputsRecord { worktree, task, config, files } = *outputs;
        let config = config.as_bytes();
        // What the store already holds: the files, and the task's link to
        // the configuration. A read that finds a damaged database holds
        // neither.
        let (same_files, linked): (bool, bool) = self.records.read(|conn| {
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
            Ok((stored.as_deref() == files, linked))
        })?;
        if same_files && linked {
            return Ok(false);
        }
        let stale = now - seconds(LAST_USE_GRANULARITY);
        self.records.write(|tx| {
            // A worktree with a record has a row, which the trim reads.
            tx.prepare_cached(
                "INSERT INTO worktrees (worktree, last_used) VALUES (?1, ?2)
                 ON CONFLICT (worktree) DO UPDATE SET last_used = ?2 WHERE last_used < ?3",
            )?
            .execute(params![worktree, now, stale])?;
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
        self.results.write(|tx| {
            let mut index = tx.prepare_cached(
                "UPDATE index_entries SET last_used = ?1
                 WHERE weak = ?2 AND selector = ?3 AND last_used < ?4",
            )?;
            let mut results = tx.prepare_cached(
                "UPDATE results SET last_used = ?1
                 WHERE strong = ?3 AND trust = ?2 AND envs = ?4 AND last_used < ?5",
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
                    used.trust.name().as_str(),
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
        self.results.write(|tx| {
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
        self.results.read(|conn| {
            conn.prepare_cached("SELECT value FROM last_summaries WHERE worktree = ?1")?
                .query_row([worktree], |row| row.get(0))
                .optional()
        })
    }

    /// Remove the results and last runs that passed `limits`, unless a run
    /// trimmed within the trim interval. `worktree_exists` says whether a
    /// worktree's folder is still there. Returns whether this call trimmed.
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
        self.results.write(|tx| {
            claimed = claim_trim(tx, now, limits)?;
            Ok(())
        })?;
        if !claimed {
            return Ok(false);
        }

        let worktrees: Vec<(Str, i64)> = self.results.read(|conn| {
            conn.prepare(
                "SELECT worktree, MAX(updated) FROM (
                    SELECT worktree, updated FROM last_runs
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
        self.results.write(|tx| {
            for worktree in &gone {
                tx.execute("DELETE FROM last_runs WHERE worktree = ?1", [worktree.as_str()])?;
                tx.execute("DELETE FROM last_summaries WHERE worktree = ?1", [worktree.as_str()])?;
            }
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
            let _ = std::fs::remove_file(self.results.dir.join(archive.as_str()).as_path());
        }
        self.remove_orphan_archives(limits.orphan_archive_age)?;
        tracing::debug!(
            worktrees = gone.len(),
            archives = archives.len(),
            "trimmed the local task cache"
        );
        Ok(true)
    }

    /// End a run in `worktree`: say that a run used the worktree, where the
    /// stored time is over an hour old, and remove the records of the
    /// worktrees that passed the idle limit or whose folder is gone, unless
    /// a run did within the trim interval. `worktree_exists` says whether a
    /// worktree's folder is still there. Returns whether this call trimmed.
    ///
    /// The records database keeps the time of its last trim itself, so the
    /// results' trim doesn't move its turn, and neither does the results
    /// database of a new cache version.
    pub fn trim_records(
        &self,
        now: i64,
        limits: &Limits,
        worktree: &str,
        worktree_exists: impl Fn(&str) -> bool,
    ) -> anyhow::Result<bool> {
        let stale = now - seconds(LAST_USE_GRANULARITY);
        // Most runs have nothing to write, and take no write lock.
        let (used_long_ago, due): (bool, bool) = self.records.read(|conn| {
            let used_long_ago = conn
                .prepare_cached("SELECT 1 FROM worktrees WHERE worktree = ?1 AND last_used < ?2")?
                .exists(params![worktree, stale])?;
            Ok((used_long_ago, trim_is_due(conn, now, limits)?))
        })?;
        if !used_long_ago && !due {
            return Ok(false);
        }
        let mut claimed = false;
        self.records.write(|tx| {
            tx.prepare_cached(
                "UPDATE worktrees SET last_used = ?1 WHERE worktree = ?2 AND last_used < ?3",
            )?
            .execute(params![now, worktree, stale])?;
            claimed = due && claim_trim(tx, now, limits)?;
            Ok(())
        })?;
        if !claimed {
            return Ok(false);
        }

        let worktrees: Vec<Str> = self.records.read(|conn| {
            conn.prepare("SELECT worktree FROM worktrees")?
                .query_map([], |row| Ok(Str::from(&*row.get::<_, Box<str>>(0)?)))?
                .collect()
        })?;
        let gone: Vec<Str> =
            worktrees.into_iter().filter(|worktree| !worktree_exists(worktree)).collect();
        let idle_before = now - seconds(limits.idle_worktree);
        let mut removed = 0;
        self.records.write(|tx| {
            // The transaction reads which worktrees are idle, so one that a
            // run marked as used a moment ago keeps its records.
            for table in ["config_outputs", "task_configs"] {
                let idle = vt_str::format!(
                    "DELETE FROM {table} WHERE worktree IN
                        (SELECT worktree FROM worktrees WHERE last_used < ?1)"
                );
                tx.execute(&idle, [idle_before])?;
            }
            removed = tx.execute("DELETE FROM worktrees WHERE last_used < ?1", [idle_before])?;
            for worktree in &gone {
                for table in ["config_outputs", "task_configs"] {
                    let folder_gone = vt_str::format!("DELETE FROM {table} WHERE worktree = ?1");
                    tx.execute(&folder_gone, [worktree.as_str()])?;
                }
                removed +=
                    tx.execute("DELETE FROM worktrees WHERE worktree = ?1", [worktree.as_str()])?;
            }
            Ok(())
        })?;
        tracing::debug!(worktrees = removed, "trimmed the worktree records");
        Ok(true)
    }

    /// Remove the files under `archives` that no result names and that are
    /// older than `age`: archives whose run stopped before it recorded them,
    /// and downloads that never finished.
    fn remove_orphan_archives(&self, age: Duration) -> anyhow::Result<()> {
        let named: FxHashSet<Str> = self.results.read(|conn| {
            conn.prepare("SELECT archive FROM results WHERE archive IS NOT NULL")?
                .query_map([], |row| Ok(Str::from(&*row.get::<_, Box<str>>(0)?)))?
                .collect()
        })?;
        let archives = self.results.dir.join("archives");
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
        let store = open(&tmp, "v1");
        (tmp, store)
    }

    fn folder(tmp: &TempDir, name: &str) -> AbsolutePathBuf {
        AbsolutePathBuf::new(tmp.path().join(name)).unwrap()
    }

    /// The store under `tmp` whose results are in the folder `results`. The
    /// worktree records are in `worktrees`, whatever the results' folder.
    fn open(tmp: &TempDir, results: &str) -> LocalStore {
        LocalStore::open(&folder(tmp, results), &folder(tmp, "worktrees")).unwrap()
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
            trust: &TrustClass::Local,
            strong,
            envs: &ENVS,
            value: b"value",
            archive,
        }
    }

    /// The result the store holds for `strong` and [`ENVS`] in the class
    /// `trust`.
    fn result(store: &LocalStore, trust: &TrustClass, strong: &Digest) -> Option<Vec<u8>> {
        store.result(trust, strong, &ENVS).unwrap()
    }

    const DAY: i64 = 24 * 60 * 60;

    #[test]
    fn reopening_keeps_records() {
        let (tmp, store) = temp_store();
        let (weak, selector, strong) = (digest(1), digest(2), digest(3));
        store.record(&record("/w", &weak, &selector, &strong, None), 100).unwrap();
        drop(store);

        let store = open(&tmp, "v1");
        assert_eq!(result(&store, &TrustClass::Local, &strong).as_deref(), Some(&b"value"[..]));
        assert_eq!(result(&store, &TrustClass::Protected, &strong), None);
    }

    /// The worktree records are in a folder of their own: a store with the
    /// results of another cache version, or with none after
    /// `vp cache clean`, reads what the first one recorded.
    #[test]
    fn the_worktree_records_outlive_the_results() {
        let tmp = TempDir::new().unwrap();
        let (config, strong) = (digest(1), digest(3));
        let store = open(&tmp, "v1");
        store.record(&record("/w", &digest(1), &digest(2), &strong, None), 100).unwrap();
        assert!(store.record_outputs(&outputs("/w", &config, Some(b"files")), 100).unwrap());
        drop(store);

        let next = open(&tmp, "v2");
        assert_eq!(result(&next, &TrustClass::Local, &strong), None);
        assert_eq!(next.config_outputs("/w", &config).unwrap().as_deref(), Some(&b"files"[..]));
        assert_eq!(next.task_outputs("/w", b"task").unwrap(), [(config, b"files".to_vec())]);
        drop(next);

        std::fs::remove_dir_all(folder(&tmp, "v1")).unwrap();
        let cleaned = open(&tmp, "v1");
        assert_eq!(result(&cleaned, &TrustClass::Local, &strong), None);
        assert_eq!(cleaned.task_outputs("/w", b"task").unwrap(), [(config, b"files".to_vec())]);
    }

    /// Two input states of one task keep two results, and both selectors
    /// stay in the index.
    #[test]
    fn states_of_one_task_coexist() {
        let (_tmp, store) = temp_store();
        let weak = digest(1);
        store.record(&record("/w", &weak, &digest(2), &digest(3), None), 100).unwrap();
        store.record(&record("/w", &weak, &digest(4), &digest(5), None), 200).unwrap();
        assert!(result(&store, &TrustClass::Local, &digest(3)).is_some());
        assert!(result(&store, &TrustClass::Local, &digest(5)).is_some());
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
            let results = store.results(&TrustClass::Local, &strong, limit).unwrap();
            results.into_iter().map(|result| result.value).collect()
        };
        assert_eq!(values(8), [b"prod".to_vec(), b"dev".to_vec()]);
        assert_eq!(values(1), [b"prod".to_vec()]);
        assert!(store.results(&TrustClass::Protected, &strong, 8).unwrap().is_empty());
        assert_eq!(
            store.result(&TrustClass::Local, &strong, &DEV).unwrap().as_deref(),
            Some(&b"dev"[..])
        );

        // A hit on the older state makes it the first to try, and the
        // worktree's last run.
        let used = Used { weak, selector, trust: TrustClass::Local, strong, envs: DEV };
        store.touch(std::slice::from_ref(&used), 2 * 3600).unwrap();
        assert_eq!(values(8), [b"dev".to_vec(), b"prod".to_vec()]);
        store.set_last_run("/w", b"task", b"key", &used, 2 * 3600).unwrap();
        assert_eq!(store.last_run("/w", b"task").unwrap().unwrap().envs, DEV);

        // Removing one state leaves the other.
        store.remove_result(&TrustClass::Local, &strong, &DEV).unwrap();
        assert_eq!(values(8), [b"prod".to_vec()]);
    }

    /// A result keeps the class of the run that built it, with the branch or
    /// the commit. A lookup that accepts one branch's results gets no other
    /// branch's.
    #[test]
    fn results_of_two_branches_stay_apart() {
        let (_tmp, store) = temp_store();
        let (weak, selector, strong) = (digest(1), digest(2), digest(3));
        let base = record("/w", &weak, &selector, &strong, None);
        let feature = TrustClass::Shared("feature".into());
        let other = TrustClass::Shared("other".into());
        let queue = TrustClass::Queue("feature".into());
        let stored: [(&TrustClass, &[u8]); 5] = [
            (&feature, b"feature"),
            (&other, b"other"),
            (&queue, b"queue"),
            (&TrustClass::Protected, b"protected"),
            (&TrustClass::Local, b"local"),
        ];
        for (now, (trust, value)) in (100..).step_by(100).zip(stored) {
            store.record(&Record { trust, value, ..base }, now).unwrap();
        }

        let values = |trust: &TrustClass| -> Vec<Vec<u8>> {
            let results = store.results(trust, &strong, 8).unwrap();
            results.into_iter().map(|result| result.value).collect()
        };
        for (trust, value) in stored {
            assert_eq!(values(trust), [value.to_vec()]);
            assert_eq!(store.result(trust, &strong, &ENVS).unwrap().as_deref(), Some(value));
        }
        // The start of a branch's name is another branch's name.
        assert!(values(&TrustClass::Shared("feat".into())).is_empty());
        assert!(values(&TrustClass::Queue("other".into())).is_empty());

        // Removing one branch's result leaves the other's.
        store.remove_result(&feature, &strong, &ENVS).unwrap();
        assert!(values(&feature).is_empty());
        assert_eq!(values(&other), [b"other".to_vec()]);
        assert_eq!(values(&queue), [b"queue".to_vec()]);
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
        assert!(result(&store, &TrustClass::Local, &strong).is_some());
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

    /// A results database that isn't one is replaced with an empty one, and
    /// its archives go with it. The worktree records stay.
    #[test]
    fn a_damaged_database_starts_empty() {
        let tmp = TempDir::new().unwrap();
        let config = digest(4);
        let store = open(&tmp, "v1");
        store.record_outputs(&outputs("/w", &config, Some(b"files")), 100).unwrap();
        drop(store);
        let dir = folder(&tmp, "v1");
        for name in ["cache.db-wal", "cache.db-shm"] {
            let _ = std::fs::remove_file(dir.join(name).as_path());
        }
        std::fs::write(dir.join("cache.db").as_path(), vec![0x5a; 4096]).unwrap();
        std::fs::create_dir_all(dir.join("archives/ab").as_path()).unwrap();
        std::fs::write(dir.join("archives/ab/old.tar.zst").as_path(), b"archive").unwrap();

        let store = open(&tmp, "v1");
        assert_eq!(result(&store, &TrustClass::Local, &digest(3)), None);
        assert!(!dir.join("archives").as_path().exists());
        store.record(&record("/w", &digest(1), &digest(2), &digest(3), None), 100).unwrap();
        assert!(result(&store, &TrustClass::Local, &digest(3)).is_some());
        assert_eq!(store.config_outputs("/w", &config).unwrap().as_deref(), Some(&b"files"[..]));
    }

    /// A records database that isn't one is replaced with an empty one. The
    /// results and their archives stay.
    #[test]
    fn damaged_worktree_records_start_empty() {
        let tmp = TempDir::new().unwrap();
        let (config, strong) = (digest(4), digest(3));
        let archive = "archives/ab/kept.tar.zst";
        let store = open(&tmp, "v1");
        store.record(&record("/w", &digest(1), &digest(2), &strong, Some(archive)), 100).unwrap();
        write_archive(&store, archive);
        store.record_outputs(&outputs("/w", &config, Some(b"files")), 100).unwrap();
        drop(store);
        let records = folder(&tmp, "worktrees");
        for name in ["worktrees.db-wal", "worktrees.db-shm"] {
            let _ = std::fs::remove_file(records.join(name).as_path());
        }
        std::fs::write(records.join("worktrees.db").as_path(), vec![0x5a; 4096]).unwrap();

        let store = open(&tmp, "v1");
        assert_eq!(store.config_outputs("/w", &config).unwrap(), None);
        assert!(store.task_outputs("/w", b"task").unwrap().is_empty());
        assert!(result(&store, &TrustClass::Local, &strong).is_some());
        assert!(store.dir().join(archive).as_path().exists());
        assert!(store.record_outputs(&outputs("/w", &config, Some(b"again")), 200).unwrap());
        assert_eq!(store.config_outputs("/w", &config).unwrap().as_deref(), Some(&b"again"[..]));
    }

    /// A records folder that can't be made fails the open, and the error
    /// names it: the run then keeps no local cache at all.
    #[test]
    fn an_unusable_records_folder_fails_the_open() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(folder(&tmp, "worktrees").as_path(), b"a file").unwrap();
        let opened = LocalStore::open(&folder(&tmp, "v1"), &folder(&tmp, "worktrees/v1"));
        let err = vt_str::format!("{:#}", opened.unwrap_err());
        assert!(err.contains("the worktree records at"), "{err}");
        assert!(err.contains("worktrees"), "{err}");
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

        assert_eq!(result(&store, &TrustClass::Local, &digest(3)), None);
        assert!(result(&store, &TrustClass::Local, &digest(5)).is_some());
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
        assert_eq!(result(&store, &TrustClass::Local, &digest(3)), None);
        assert_eq!(result(&store, &TrustClass::Local, &digest(6)), None);
        assert!(result(&store, &TrustClass::Local, &digest(9)).is_some());
    }

    /// What a run or a hit of the configuration `config` under `b"task"`
    /// left in `worktree`.
    fn outputs<'a>(
        worktree: &'a str,
        config: &'a Digest,
        files: Option<&'a [u8]>,
    ) -> OutputsRecord<'a> {
        OutputsRecord { worktree, task: b"task", config, files }
    }

    /// When the store wrote the one row that `table` holds for `config`.
    fn updated(store: &LocalStore, table: &str, config: &Digest) -> i64 {
        let query = vt_str::format!("SELECT updated FROM {table} WHERE config = ?1");
        store.records.conn().query_one(&query, [config.as_bytes()], |row| row.get(0)).unwrap()
    }

    /// When a run last used `worktree`, as the records database has it.
    fn last_used(store: &LocalStore, worktree: &str) -> Option<i64> {
        let conn = store.records.conn();
        conn.query_one("SELECT last_used FROM worktrees WHERE worktree = ?1", [worktree], |row| {
            row.get(0)
        })
        .optional()
        .unwrap()
    }

    /// A configuration's files are kept for its worktree, and written only
    /// when they change.
    #[test]
    fn config_outputs_round_trip() {
        let (_tmp, store) = temp_store();
        let (client, server) = (digest(1), digest(2));
        assert_eq!(store.config_outputs("/w", &client).unwrap(), None);
        assert!(store.record_outputs(&outputs("/w", &client, Some(b"files")), 10).unwrap());
        assert_eq!(store.config_outputs("/w", &client).unwrap().as_deref(), Some(&b"files"[..]));
        assert_eq!(store.config_outputs("/other", &client).unwrap(), None);
        assert_eq!(store.config_outputs("/w", &server).unwrap(), None);

        assert!(!store.record_outputs(&outputs("/w", &client, Some(b"files")), 20).unwrap());
        assert_eq!(updated(&store, "config_outputs", &client), 10);
        assert!(store.record_outputs(&outputs("/w", &client, Some(b"more")), 30).unwrap());
        assert_eq!(store.config_outputs("/w", &client).unwrap().as_deref(), Some(&b"more"[..]));
        assert_eq!(updated(&store, "config_outputs", &client), 30);
        // The task's link to the configuration stays as first written.
        assert_eq!(updated(&store, "task_configs", &client), 10);

        assert!(store.record_outputs(&outputs("/w", &client, None), 40).unwrap());
        assert_eq!(store.config_outputs("/w", &client).unwrap(), None);
        assert!(!store.record_outputs(&outputs("/w", &client, None), 50).unwrap());
    }

    /// A task lists the configurations it ran or hit under that own files.
    /// Two tasks with one configuration share its files.
    #[test]
    fn a_task_lists_the_outputs_of_its_configurations() {
        let (_tmp, store) = temp_store();
        let (client, server, noop) = (digest(1), digest(2), digest(3));
        store.record_outputs(&outputs("/w", &server, Some(b"server")), 10).unwrap();
        store.record_outputs(&outputs("/w", &client, Some(b"client")), 10).unwrap();
        // A configuration that owns nothing is linked, and not listed.
        assert!(store.record_outputs(&outputs("/w", &noop, None), 10).unwrap());
        assert!(!store.record_outputs(&outputs("/w", &noop, None), 20).unwrap());
        assert_eq!(
            store.task_outputs("/w", b"task").unwrap(),
            [(client, b"client".to_vec()), (server, b"server".to_vec())]
        );
        assert!(store.task_outputs("/other", b"task").unwrap().is_empty());
        assert!(store.task_outputs("/w", b"rebuild").unwrap().is_empty());

        // Another task runs under `client` and leaves its files as they are:
        // the store links it, and both tasks read the same files.
        let rebuild = OutputsRecord { task: b"rebuild", ..outputs("/w", &client, Some(b"client")) };
        assert!(store.record_outputs(&rebuild, 30).unwrap());
        assert_eq!(updated(&store, "config_outputs", &client), 10);
        assert_eq!(store.task_outputs("/w", b"rebuild").unwrap(), [(client, b"client".to_vec())]);
        let changed = OutputsRecord { files: Some(b"changed"), ..rebuild };
        assert!(store.record_outputs(&changed, 40).unwrap());
        assert_eq!(store.task_outputs("/w", b"task").unwrap()[0], (client, b"changed".to_vec()));
    }

    /// What a worktree's configurations own goes with its tasks' links to
    /// them when no run used the worktree for the idle limit, or when its
    /// folder is gone. The worktree of the run that trims stays: the run
    /// says it used the worktree before it looks for the idle ones.
    #[test]
    fn the_records_trim_forgets_gone_and_idle_worktrees() {
        let (_tmp, store) = temp_store();
        let (a, b) = (digest(1), digest(2));
        let run = |worktree, now| {
            store.record_outputs(&outputs(worktree, &a, Some(b"a")), now).unwrap();
            store.record_outputs(&outputs(worktree, &b, Some(b"b")), now).unwrap();
        };
        run("/gone", 31 * DAY);
        run("/idle", 0);
        run("/live", 31 * DAY);
        // The worktree of the run that trims: its records are as old as the
        // idle worktree's.
        run("/this", 0);
        // A worktree whose runs left no files has a link alone.
        store.record_outputs(&outputs("/linked", &a, None), 31 * DAY).unwrap();

        let exists = |worktree: &str| worktree != "/gone";
        assert!(store.trim_records(31 * DAY, &Limits::DEFAULT, "/this", exists).unwrap());

        for worktree in ["/gone", "/idle"] {
            assert_eq!(store.config_outputs(worktree, &a).unwrap(), None);
            assert!(store.task_outputs(worktree, b"task").unwrap().is_empty());
            assert_eq!(last_used(&store, worktree), None);
        }
        for worktree in ["/live", "/this"] {
            assert_eq!(store.task_outputs(worktree, b"task").unwrap().len(), 2);
            assert_eq!(last_used(&store, worktree), Some(31 * DAY));
        }
        let rows = |table: &str| -> i64 {
            let query = vt_str::format!("SELECT COUNT(*) FROM {table}");
            store.records.conn().query_one(&query, (), |row| row.get(0)).unwrap()
        };
        assert_eq!(rows("config_outputs"), 4);
        assert_eq!(rows("task_configs"), 5);
        assert_eq!(rows("worktrees"), 3);
    }

    /// A run says it used its worktree once the stored time is over an hour
    /// old, whether or not a trim is due, and the records trim runs once per
    /// interval, apart from the results'.
    #[test]
    fn the_records_trim_marks_the_worktree_as_used() {
        let (_tmp, store) = temp_store();
        let config = digest(1);
        let trim = |now| store.trim_records(now, &Limits::DEFAULT, "/w", |_| true).unwrap();
        // A worktree without a record gets no row.
        assert!(trim(0));
        assert_eq!(last_used(&store, "/w"), None);

        store.record_outputs(&outputs("/w", &config, Some(b"files")), 0).unwrap();
        assert_eq!(last_used(&store, "/w"), Some(0));
        assert!(!trim(3600));
        assert_eq!(last_used(&store, "/w"), Some(0));
        assert!(!trim(3601));
        assert_eq!(last_used(&store, "/w"), Some(3601));
        // A run that changes a record says so too.
        store.record_outputs(&outputs("/w", &config, Some(b"more")), 3 * 3600).unwrap();
        assert_eq!(last_used(&store, "/w"), Some(3 * 3600));
        store.record_outputs(&outputs("/w", &config, Some(b"most")), 3 * 3600 + 60).unwrap();
        assert_eq!(last_used(&store, "/w"), Some(3 * 3600));

        // The results' trim leaves the records' turn.
        assert!(store.trim(DAY - 1, &Limits::DEFAULT, |_| true).unwrap());
        assert!(!trim(DAY - 1));
        assert!(trim(DAY));
        assert!(!store.trim(DAY, &Limits::DEFAULT, |_| true).unwrap());
    }

    /// The results' trim reads no record: a worktree whose last runs it
    /// forgets keeps what its configurations own, and a worktree that has
    /// records alone is none of its business.
    #[test]
    fn the_results_trim_leaves_the_worktree_records() {
        let (_tmp, store) = temp_store();
        let config = digest(1);
        store.record(&record("/gone", &digest(1), &digest(2), &digest(3), None), 0).unwrap();
        for worktree in ["/gone", "/failed"] {
            store.record_outputs(&outputs(worktree, &config, Some(b"files")), 0).unwrap();
        }

        assert!(store.trim(31 * DAY, &Limits::DEFAULT, |worktree| worktree != "/gone").unwrap());

        assert!(store.last_run("/gone", b"task").unwrap().is_none());
        for worktree in ["/gone", "/failed"] {
            assert_eq!(
                store.task_outputs(worktree, b"task").unwrap(),
                [(config, b"files".to_vec())]
            );
        }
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
        let used = Used { weak, selector, trust: TrustClass::Local, strong, envs: ENVS };
        let last_used = |store: &LocalStore| -> i64 {
            let conn = store.results.conn();
            conn.query_one("SELECT last_used FROM results", (), |row| row.get(0)).unwrap()
        };
        store.touch(std::slice::from_ref(&used), 60).unwrap();
        assert_eq!(last_used(&store), 0);
        store.touch(std::slice::from_ref(&used), 2 * 3600).unwrap();
        assert_eq!(last_used(&store), 2 * 3600);
    }

    /// `synchronous` is `NORMAL` only when the database is in WAL mode (see `enable_wal` for why).
    #[test]
    fn sync_is_relaxed_only_in_wal_mode() {
        let (_tmp, store) = temp_store();
        for database in [&store.results, &store.records] {
            let (mode, sync): (Box<str>, _) = {
                let conn = database.conn();
                (
                    conn.query_one("PRAGMA journal_mode", (), |r| r.get(0)).unwrap(),
                    conn.query_one("PRAGMA synchronous", (), |r| r.get(0)).unwrap(),
                )
            };
            assert_eq!((&*mode, sync), ("wal", 1), "{}", database.kind.name); // 1 = NORMAL
        }

        // An in-memory database can't use WAL: `journal_mode=WAL` leaves it in `memory` mode,
        // and `synchronous` keeps the SQLite default, FULL.
        let memory = Connection::open_in_memory().unwrap();
        enable_wal(&memory).unwrap();
        let mode: Box<str> = memory.query_one("PRAGMA journal_mode", (), |r| r.get(0)).unwrap();
        let sync = memory.query_one("PRAGMA synchronous", (), |r| r.get(0)).unwrap();
        assert_eq!((&*mode, sync), ("memory", 2)); // 2 = FULL
    }
}
