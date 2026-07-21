use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use weave_core::{
    EntityRef, EvaluationError, Name, RelationshipReader, RelationshipSnapshot, RelationshipTuple,
    Revision, TenantId,
};

use super::{BenchStore, database_error, validate_revision};
use crate::dataset::{
    LIVE, Record, decode_forward, decode_resource, decode_reverse, forward_key, forward_prefix,
    kind_tag, record_at, record_to_tuple, relation_tag, resource_key, resource_prefix, reverse_key,
    reverse_prefix, spine_records, upper_bound,
};

pub struct SqliteStore {
    path: PathBuf,
    latest: AtomicU64,
    pool: Mutex<Vec<Connection>>,
    connection_count: AtomicUsize,
}

impl SqliteStore {
    fn open_connection(path: &Path) -> Result<Connection> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(Duration::from_secs(30))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA temp_store=MEMORY;
             PRAGMA cache_size=-65536;
             PRAGMA mmap_size=268435456;",
        )?;
        Ok(connection)
    }

    fn with_connection<T>(&self, operation: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        const MAX_CONNECTIONS: usize = 48;
        let connection = loop {
            if let Some(connection) = self
                .pool
                .lock()
                .map_err(|_| anyhow::anyhow!("SQLite pool lock poisoned"))?
                .pop()
            {
                break connection;
            }
            let current = self.connection_count.load(Ordering::Acquire);
            if current < MAX_CONNECTIONS
                && self
                    .connection_count
                    .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                match Self::open_connection(&self.path) {
                    Ok(connection) => break connection,
                    Err(error) => {
                        self.connection_count.fetch_sub(1, Ordering::AcqRel);
                        return Err(error);
                    }
                }
            }
            std::thread::yield_now();
        };
        let result = operation(&connection);
        self.pool
            .lock()
            .map_err(|_| anyhow::anyhow!("SQLite pool lock poisoned"))?
            .push(connection);
        result
    }

    fn insert_records(connection: &mut Connection, rows: &[(Record, u64)]) -> Result<()> {
        let transaction = connection.transaction()?;
        {
            let mut forward = transaction
                .prepare_cached("INSERT OR REPLACE INTO forward(k, deleted) VALUES (?1, ?2)")?;
            let mut reverse = transaction
                .prepare_cached("INSERT OR REPLACE INTO reverse(k, deleted) VALUES (?1, ?2)")?;
            let mut resources = transaction
                .prepare_cached("INSERT OR IGNORE INTO resources(k, deleted) VALUES (?1, ?2)")?;
            for (record, created) in rows {
                forward.execute(params![
                    forward_key(*record, *created).as_slice(),
                    LIVE.to_be_bytes().as_slice()
                ])?;
                reverse.execute(params![
                    reverse_key(*record, *created).as_slice(),
                    LIVE.to_be_bytes().as_slice()
                ])?;
                resources.execute(params![
                    resource_key(*record, *created).as_slice(),
                    LIVE.to_be_bytes().as_slice()
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    fn query_forward(&self, prefix: &[u8], revision: Revision) -> Result<Vec<RelationshipTuple>> {
        self.with_connection(|connection| {
            let upper = upper_bound(prefix);
            let mut statement = connection.prepare_cached(
                "SELECT k, deleted FROM forward WHERE k >= ?1 AND k < ?2 ORDER BY k",
            )?;
            let mut rows = statement.query(params![prefix, upper])?;
            let mut tuples = Vec::new();
            while let Some(row) = rows.next()? {
                let key: Vec<u8> = row.get(0)?;
                let deleted: Vec<u8> = row.get(1)?;
                let deleted = u64::from_be_bytes(deleted.as_slice().try_into()?);
                if let Some(record) = decode_forward(&key, deleted, revision)? {
                    tuples.push(record_to_tuple(record)?);
                }
            }
            Ok(tuples)
        })
    }

    fn query_reverse(
        &self,
        prefix: &[u8],
        resource_kind: u8,
        relation: u8,
        revision: Revision,
    ) -> Result<Vec<RelationshipTuple>> {
        self.with_connection(|connection| {
            let upper = upper_bound(prefix);
            let mut statement = connection.prepare_cached(
                "SELECT k, deleted FROM reverse WHERE k >= ?1 AND k < ?2 ORDER BY k",
            )?;
            let mut rows = statement.query(params![prefix, upper])?;
            let mut tuples = Vec::new();
            while let Some(row) = rows.next()? {
                let key: Vec<u8> = row.get(0)?;
                let deleted: Vec<u8> = row.get(1)?;
                let deleted = u64::from_be_bytes(deleted.as_slice().try_into()?);
                if let Some(record) = decode_reverse(&key, deleted, revision)?
                    && record.resource_kind == resource_kind
                    && record.relation == relation
                {
                    tuples.push(record_to_tuple(record)?);
                }
            }
            Ok(tuples)
        })
    }
}

impl RelationshipReader for SqliteStore {
    fn latest_revision(&self) -> Result<Revision, EvaluationError> {
        Ok(Revision::from_u64(self.latest.load(Ordering::Acquire)))
    }

    fn snapshot(
        &self,
        revision: Revision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError> {
        validate_revision(self.latest.load(Ordering::Acquire), revision)?;
        Ok(Box::new(SqliteSnapshot {
            store: self,
            revision,
        }))
    }
}

struct SqliteSnapshot<'a> {
    store: &'a SqliteStore,
    revision: Revision,
}

impl RelationshipSnapshot for SqliteSnapshot<'_> {
    fn revision(&self) -> Revision {
        self.revision
    }

    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        if tenant.as_str() != "t1" {
            return Ok(Vec::new());
        }
        let kind = kind_tag(resource.kind().as_str()).map_err(database_error)?;
        let id = resource.id().parse().map_err(database_error)?;
        let relation = relation_tag(relation.as_str()).map_err(database_error)?;
        self.store
            .query_forward(&forward_prefix(kind, id, relation), self.revision)
            .map_err(database_error)
    }

    fn list_resources(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
    ) -> Result<Vec<EntityRef>, EvaluationError> {
        if tenant.as_str() != "t1" {
            return Ok(Vec::new());
        }
        let kind = kind_tag(resource_type.as_str()).map_err(database_error)?;
        self.store
            .with_connection(|connection| {
                let prefix = resource_prefix(kind);
                let upper = upper_bound(&prefix);
                let mut statement = connection.prepare_cached(
                    "SELECT k, deleted FROM resources WHERE k >= ?1 AND k < ?2 ORDER BY k",
                )?;
                let mut rows = statement.query(params![prefix, upper])?;
                let mut ids = BTreeSet::new();
                while let Some(row) = rows.next()? {
                    let key: Vec<u8> = row.get(0)?;
                    let deleted: Vec<u8> = row.get(1)?;
                    let deleted = u64::from_be_bytes(deleted.as_slice().try_into()?);
                    if let Some((_, id)) = decode_resource(&key, deleted, self.revision)? {
                        ids.insert(id);
                    }
                }
                ids.into_iter()
                    .map(|id| {
                        EntityRef::new(resource_type.as_str(), id.to_string()).map_err(Into::into)
                    })
                    .collect()
            })
            .map_err(database_error)
    }
}

impl BenchStore for SqliteStore {
    const NAME: &'static str = "SQLite";

    fn create(path: &Path, _maximum_records: u64) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Self::open_connection(path)?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS metadata(key TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS forward(k BLOB PRIMARY KEY, deleted BLOB NOT NULL) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS reverse(k BLOB PRIMARY KEY, deleted BLOB NOT NULL) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS resources(k BLOB PRIMARY KEY, deleted BLOB NOT NULL) WITHOUT ROWID;
             INSERT OR IGNORE INTO metadata(key, value) VALUES ('latest_revision', 0);",
        )?;
        let latest = connection
            .query_row(
                "SELECT value FROM metadata WHERE key='latest_revision'",
                [],
                |row| row.get::<_, u64>(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(Self {
            path: path.to_path_buf(),
            latest: AtomicU64::new(latest),
            pool: Mutex::new(vec![connection]),
            connection_count: AtomicUsize::new(1),
        })
    }

    fn reopen(&mut self) -> Result<Duration> {
        self.pool
            .get_mut()
            .map_err(|_| anyhow::anyhow!("SQLite pool lock poisoned"))?
            .clear();
        self.connection_count.store(0, Ordering::Release);
        let started = Instant::now();
        let connection = Self::open_connection(&self.path)?;
        let elapsed = started.elapsed();
        self.pool
            .get_mut()
            .map_err(|_| anyhow::anyhow!("SQLite pool lock poisoned"))?
            .push(connection);
        self.connection_count.store(1, Ordering::Release);
        Ok(elapsed)
    }

    fn load_range(&self, start: u64, end: u64, batch_size: usize) -> Result<Duration> {
        let started = Instant::now();
        let spine = spine_records();
        let mut connection = Self::open_connection(&self.path)?;
        let mut batch = Vec::with_capacity(batch_size);
        for position in start..end {
            let record = usize::try_from(position)
                .ok()
                .and_then(|index| spine.get(index).copied())
                .unwrap_or_else(|| record_at(position - u64::try_from(spine.len()).unwrap_or(0)));
            batch.push((record, 1));
            if batch.len() == batch_size {
                Self::insert_records(&mut connection, &batch)?;
                batch.clear();
            }
        }
        if !batch.is_empty() {
            Self::insert_records(&mut connection, &batch)?;
        }
        let latest = self.latest.load(Ordering::Acquire).max(1);
        connection.execute(
            "UPDATE metadata SET value=?1 WHERE key='latest_revision'",
            [latest],
        )?;
        self.latest.store(latest, Ordering::Release);
        Ok(started.elapsed())
    }

    fn apply(
        &self,
        deletes: &[(Record, u64)],
        touches: &[(Record, u64)],
        revision: u64,
    ) -> Result<()> {
        let mut connection = Self::open_connection(&self.path)?;
        let transaction = connection.transaction()?;
        for (record, created) in deletes {
            let deleted = revision.to_be_bytes();
            transaction.execute(
                "UPDATE forward SET deleted=?1 WHERE k=?2",
                params![
                    deleted.as_slice(),
                    forward_key(*record, *created).as_slice()
                ],
            )?;
            transaction.execute(
                "UPDATE reverse SET deleted=?1 WHERE k=?2",
                params![
                    deleted.as_slice(),
                    reverse_key(*record, *created).as_slice()
                ],
            )?;
        }
        for (record, created) in touches {
            transaction.execute(
                "INSERT INTO forward(k, deleted) VALUES (?1, ?2)",
                params![
                    forward_key(*record, *created).as_slice(),
                    LIVE.to_be_bytes().as_slice()
                ],
            )?;
            transaction.execute(
                "INSERT INTO reverse(k, deleted) VALUES (?1, ?2)",
                params![
                    reverse_key(*record, *created).as_slice(),
                    LIVE.to_be_bytes().as_slice()
                ],
            )?;
            transaction.execute(
                "INSERT OR IGNORE INTO resources(k, deleted) VALUES (?1, ?2)",
                params![
                    resource_key(*record, *created).as_slice(),
                    LIVE.to_be_bytes().as_slice()
                ],
            )?;
        }
        transaction.execute(
            "UPDATE metadata SET value=?1 WHERE key='latest_revision'",
            [revision],
        )?;
        transaction.commit()?;
        self.latest.store(revision, Ordering::Release);
        Ok(())
    }

    fn reverse_relation(
        &self,
        tenant: &TenantId,
        subject: &EntityRef,
        resource_type: &Name,
        relation: &Name,
        revision: Revision,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        validate_revision(self.latest.load(Ordering::Acquire), revision)?;
        if tenant.as_str() != "t1" {
            return Ok(Vec::new());
        }
        let subject_record = Record::direct(
            0,
            0,
            0,
            kind_tag(subject.kind().as_str()).map_err(database_error)?,
            subject.id().parse().map_err(database_error)?,
        );
        let subject_relation = subject
            .relation()
            .map(|name| relation_tag(name.as_str()))
            .transpose()
            .map_err(database_error)?
            .unwrap_or(0);
        let prefix = reverse_prefix(
            subject_record.subject_kind,
            subject_record.subject_id,
            subject_relation,
        );
        self.query_reverse(
            &prefix,
            kind_tag(resource_type.as_str()).map_err(database_error)?,
            relation_tag(relation.as_str()).map_err(database_error)?,
            revision,
        )
        .map_err(database_error)
    }

    fn count_versions(&self) -> Result<u64> {
        self.with_connection(|connection| {
            Ok(connection.query_row("SELECT COUNT(*) FROM forward", [], |row| row.get(0))?)
        })
    }

    fn flush(&self) -> Result<()> {
        self.with_connection(|connection| {
            connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            Ok(())
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}
