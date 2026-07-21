use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use redb::{Database, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};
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

const FORWARD: TableDefinition<&[u8], &[u8]> = TableDefinition::new("forward");
const REVERSE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("reverse");
const RESOURCES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("resources");
const METADATA: TableDefinition<&str, u64> = TableDefinition::new("metadata");

pub struct RedbStore {
    path: PathBuf,
    database: Arc<Database>,
    latest: AtomicU64,
}

impl RedbStore {
    fn read_forward(&self, prefix: &[u8], revision: Revision) -> Result<Vec<RelationshipTuple>> {
        let transaction = self.database.begin_read()?;
        let table = transaction.open_table(FORWARD)?;
        let upper = upper_bound(prefix);
        let mut tuples = Vec::new();
        for entry in table.range(prefix..upper.as_slice())? {
            let (key, deleted) = entry?;
            let deleted = u64::from_be_bytes(deleted.value().try_into()?);
            if let Some(record) = decode_forward(key.value(), deleted, revision)? {
                tuples.push(record_to_tuple(record)?);
            }
        }
        Ok(tuples)
    }

    fn read_reverse(
        &self,
        prefix: &[u8],
        resource_kind: u8,
        relation: u8,
        revision: Revision,
    ) -> Result<Vec<RelationshipTuple>> {
        let transaction = self.database.begin_read()?;
        let table = transaction.open_table(REVERSE)?;
        let upper = upper_bound(prefix);
        let mut tuples = Vec::new();
        for entry in table.range(prefix..upper.as_slice())? {
            let (key, deleted) = entry?;
            let deleted = u64::from_be_bytes(deleted.value().try_into()?);
            if let Some(record) = decode_reverse(key.value(), deleted, revision)?
                && record.resource_kind == resource_kind
                && record.relation == relation
            {
                tuples.push(record_to_tuple(record)?);
            }
        }
        Ok(tuples)
    }

    fn insert_batch(&self, rows: &[(Record, u64)]) -> Result<()> {
        let transaction = self.database.begin_write()?;
        {
            let mut forward = transaction.open_table(FORWARD)?;
            let mut reverse = transaction.open_table(REVERSE)?;
            let mut resources = transaction.open_table(RESOURCES)?;
            for (record, created) in rows {
                let live = LIVE.to_be_bytes();
                forward.insert(forward_key(*record, *created).as_slice(), live.as_slice())?;
                reverse.insert(reverse_key(*record, *created).as_slice(), live.as_slice())?;
                resources.insert(resource_key(*record, *created).as_slice(), live.as_slice())?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

impl RelationshipReader for RedbStore {
    fn latest_revision(&self) -> Result<Revision, EvaluationError> {
        Ok(Revision::from_u64(self.latest.load(Ordering::Acquire)))
    }

    fn snapshot(
        &self,
        revision: Revision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError> {
        validate_revision(self.latest.load(Ordering::Acquire), revision)?;
        Ok(Box::new(RedbSnapshot {
            store: self,
            revision,
        }))
    }
}

struct RedbSnapshot<'a> {
    store: &'a RedbStore,
    revision: Revision,
}

impl RelationshipSnapshot for RedbSnapshot<'_> {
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
        let prefix = forward_prefix(
            kind_tag(resource.kind().as_str()).map_err(database_error)?,
            resource.id().parse().map_err(database_error)?,
            relation_tag(relation.as_str()).map_err(database_error)?,
        );
        self.store
            .read_forward(&prefix, self.revision)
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
        let transaction = self.store.database.begin_read().map_err(database_error)?;
        let table = transaction.open_table(RESOURCES).map_err(database_error)?;
        let prefix = resource_prefix(kind);
        let upper = upper_bound(&prefix);
        let mut ids = BTreeSet::new();
        for entry in table
            .range(prefix.as_slice()..upper.as_slice())
            .map_err(database_error)?
        {
            let (key, deleted) = entry.map_err(database_error)?;
            let deleted = u64::from_be_bytes(deleted.value().try_into().map_err(database_error)?);
            if let Some((_, id)) =
                decode_resource(key.value(), deleted, self.revision).map_err(database_error)?
            {
                ids.insert(id);
            }
        }
        ids.into_iter()
            .map(|id| {
                EntityRef::new(resource_type.as_str(), id.to_string()).map_err(database_error)
            })
            .collect()
    }
}

impl BenchStore for RedbStore {
    const NAME: &'static str = "redb";

    fn create(path: &Path, _maximum_records: u64) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let database = if path.exists() {
            Database::open(path)?
        } else {
            Database::create(path)?
        };
        let transaction = database.begin_write()?;
        {
            transaction.open_table(FORWARD)?;
            transaction.open_table(REVERSE)?;
            transaction.open_table(RESOURCES)?;
            let mut metadata = transaction.open_table(METADATA)?;
            if metadata.get("latest_revision")?.is_none() {
                metadata.insert("latest_revision", 0)?;
            }
        }
        transaction.commit()?;
        let read = database.begin_read()?;
        let metadata = read.open_table(METADATA)?;
        let latest = metadata
            .get("latest_revision")?
            .map(|value| value.value())
            .unwrap_or(0);
        drop(metadata);
        drop(read);
        Ok(Self {
            path: path.to_path_buf(),
            database: Arc::new(database),
            latest: AtomicU64::new(latest),
        })
    }

    fn reopen(&mut self) -> Result<Duration> {
        let placeholder = Arc::new(Database::create(self.path.with_extension("placeholder"))?);
        let old = std::mem::replace(&mut self.database, placeholder);
        drop(old);
        let _ = std::fs::remove_file(self.path.with_extension("placeholder"));
        let started = Instant::now();
        self.database = Arc::new(Database::open(&self.path)?);
        Ok(started.elapsed())
    }

    fn load_range(&self, start: u64, end: u64, batch_size: usize) -> Result<Duration> {
        let started = Instant::now();
        let spine = spine_records();
        let mut batch = Vec::with_capacity(batch_size);
        for position in start..end {
            let record = usize::try_from(position)
                .ok()
                .and_then(|index| spine.get(index).copied())
                .unwrap_or_else(|| record_at(position - u64::try_from(spine.len()).unwrap_or(0)));
            batch.push((record, 1));
            if batch.len() == batch_size {
                self.insert_batch(&batch)?;
                batch.clear();
            }
        }
        if !batch.is_empty() {
            self.insert_batch(&batch)?;
        }
        let latest = self.latest.load(Ordering::Acquire).max(1);
        let transaction = self.database.begin_write()?;
        transaction
            .open_table(METADATA)?
            .insert("latest_revision", latest)?;
        transaction.commit()?;
        self.latest.store(latest, Ordering::Release);
        Ok(started.elapsed())
    }

    fn apply(
        &self,
        deletes: &[(Record, u64)],
        touches: &[(Record, u64)],
        revision: u64,
    ) -> Result<()> {
        let transaction = self.database.begin_write()?;
        {
            let mut forward = transaction.open_table(FORWARD)?;
            let mut reverse = transaction.open_table(REVERSE)?;
            let mut resources = transaction.open_table(RESOURCES)?;
            for (record, created) in deletes {
                let deleted = revision.to_be_bytes();
                forward.insert(
                    forward_key(*record, *created).as_slice(),
                    deleted.as_slice(),
                )?;
                reverse.insert(
                    reverse_key(*record, *created).as_slice(),
                    deleted.as_slice(),
                )?;
            }
            for (record, created) in touches {
                let live = LIVE.to_be_bytes();
                forward.insert(forward_key(*record, *created).as_slice(), live.as_slice())?;
                reverse.insert(reverse_key(*record, *created).as_slice(), live.as_slice())?;
                resources.insert(resource_key(*record, *created).as_slice(), live.as_slice())?;
            }
            transaction
                .open_table(METADATA)?
                .insert("latest_revision", revision)?;
        }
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
        let prefix = reverse_prefix(
            kind_tag(subject.kind().as_str()).map_err(database_error)?,
            subject.id().parse().map_err(database_error)?,
            subject
                .relation()
                .map(|name| relation_tag(name.as_str()))
                .transpose()
                .map_err(database_error)?
                .unwrap_or(0),
        );
        self.read_reverse(
            &prefix,
            kind_tag(resource_type.as_str()).map_err(database_error)?,
            relation_tag(relation.as_str()).map_err(database_error)?,
            revision,
        )
        .map_err(database_error)
    }

    fn count_versions(&self) -> Result<u64> {
        let transaction = self.database.begin_read()?;
        Ok(transaction.open_table(FORWARD)?.len()?)
    }

    fn flush(&self) -> Result<()> {
        Ok(())
    }

    fn path(&self) -> &Path {
        &self.path
    }
}
