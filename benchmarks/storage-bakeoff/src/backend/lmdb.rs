use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use heed::types::Bytes;
use heed::{Database, Env, EnvOpenOptions};
use weave_core::{
    EntityRef, EvaluationError, Name, RelationshipReader, RelationshipSnapshot, RelationshipTuple,
    Revision, TenantId,
};

use super::{BenchStore, database_error, validate_revision};
use crate::dataset::{
    LIVE, Record, decode_forward, decode_resource, decode_reverse, forward_key, forward_prefix,
    kind_tag, record_at, record_to_tuple, relation_tag, resource_key, resource_prefix, reverse_key,
    reverse_prefix, spine_records,
};

type LmdbDatabases = (
    Database<Bytes, Bytes>,
    Database<Bytes, Bytes>,
    Database<Bytes, Bytes>,
    Database<Bytes, Bytes>,
);

pub struct LmdbStore {
    path: PathBuf,
    environment: Env,
    forward: Database<Bytes, Bytes>,
    reverse: Database<Bytes, Bytes>,
    resources: Database<Bytes, Bytes>,
    metadata: Database<Bytes, Bytes>,
    map_size: usize,
    latest: AtomicU64,
}

impl LmdbStore {
    fn open_environment(path: &Path, map_size: usize) -> Result<Env> {
        std::fs::create_dir_all(path)?;
        let mut options = EnvOpenOptions::new();
        options.map_size(map_size).max_dbs(8).max_readers(1_024);
        // LMDB requires callers to guarantee the path is not concurrently opened
        // with incompatible flags. The benchmark owns this dedicated directory.
        Ok(unsafe { options.open(path)? })
    }

    fn open_databases(environment: &Env) -> Result<LmdbDatabases> {
        let mut transaction = environment.write_txn()?;
        let forward = environment.create_database(&mut transaction, Some("forward"))?;
        let reverse = environment.create_database(&mut transaction, Some("reverse"))?;
        let resources = environment.create_database(&mut transaction, Some("resources"))?;
        let metadata = environment.create_database(&mut transaction, Some("metadata"))?;
        if metadata
            .get(&transaction, &b"latest_revision"[..])?
            .is_none()
        {
            let initial = 0_u64.to_be_bytes();
            metadata.put(
                &mut transaction,
                &b"latest_revision"[..],
                initial.as_slice(),
            )?;
        }
        transaction.commit()?;
        Ok((forward, reverse, resources, metadata))
    }

    fn read_forward(&self, prefix: &[u8], revision: Revision) -> Result<Vec<RelationshipTuple>> {
        let transaction = self.environment.read_txn()?;
        let mut tuples = Vec::new();
        for entry in self.forward.prefix_iter(&transaction, prefix)? {
            let (key, deleted) = entry?;
            let deleted = u64::from_be_bytes(deleted.try_into()?);
            if let Some(record) = decode_forward(key, deleted, revision)? {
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
        let transaction = self.environment.read_txn()?;
        let mut tuples = Vec::new();
        for entry in self.reverse.prefix_iter(&transaction, prefix)? {
            let (key, deleted) = entry?;
            let deleted = u64::from_be_bytes(deleted.try_into()?);
            if let Some(record) = decode_reverse(key, deleted, revision)?
                && record.resource_kind == resource_kind
                && record.relation == relation
            {
                tuples.push(record_to_tuple(record)?);
            }
        }
        Ok(tuples)
    }

    fn insert_batch(&self, rows: &[(Record, u64)]) -> Result<()> {
        let mut transaction = self.environment.write_txn()?;
        for (record, created) in rows {
            let live = LIVE.to_be_bytes();
            self.forward.put(
                &mut transaction,
                forward_key(*record, *created).as_slice(),
                live.as_slice(),
            )?;
            self.reverse.put(
                &mut transaction,
                reverse_key(*record, *created).as_slice(),
                live.as_slice(),
            )?;
            self.resources.put(
                &mut transaction,
                resource_key(*record, *created).as_slice(),
                live.as_slice(),
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

impl RelationshipReader for LmdbStore {
    fn latest_revision(&self) -> Result<Revision, EvaluationError> {
        Ok(Revision::from_u64(self.latest.load(Ordering::Acquire)))
    }

    fn snapshot(
        &self,
        revision: Revision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError> {
        validate_revision(self.latest.load(Ordering::Acquire), revision)?;
        Ok(Box::new(LmdbSnapshot {
            store: self,
            revision,
        }))
    }
}

struct LmdbSnapshot<'a> {
    store: &'a LmdbStore,
    revision: Revision,
}

impl RelationshipSnapshot for LmdbSnapshot<'_> {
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
        let prefix = resource_prefix(kind);
        let transaction = self.store.environment.read_txn().map_err(database_error)?;
        let mut ids = BTreeSet::new();
        for entry in self
            .store
            .resources
            .prefix_iter(&transaction, prefix.as_slice())
            .map_err(database_error)?
        {
            let (key, deleted) = entry.map_err(database_error)?;
            let deleted = u64::from_be_bytes(deleted.try_into().map_err(database_error)?);
            if let Some((_, id)) =
                decode_resource(key, deleted, self.revision).map_err(database_error)?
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

impl BenchStore for LmdbStore {
    const NAME: &'static str = "LMDB";

    fn create(path: &Path, maximum_records: u64) -> Result<Self> {
        let raw_map_size = usize::try_from(maximum_records.saturating_mul(640))
            .unwrap_or(usize::MAX)
            .max(1 << 30);
        let map_size = raw_map_size
            .checked_add(65_535)
            .map(|value| value / 65_536 * 65_536)
            .unwrap_or(raw_map_size / 65_536 * 65_536);
        let environment = Self::open_environment(path, map_size)?;
        let (forward, reverse, resources, metadata) = Self::open_databases(&environment)?;
        let transaction = environment.read_txn()?;
        let latest = metadata
            .get(&transaction, &b"latest_revision"[..])?
            .map(|bytes| u64::from_be_bytes(bytes.try_into().unwrap_or_default()))
            .unwrap_or(0);
        drop(transaction);
        Ok(Self {
            path: path.to_path_buf(),
            environment,
            forward,
            reverse,
            resources,
            metadata,
            map_size,
            latest: AtomicU64::new(latest),
        })
    }

    fn reopen(&mut self) -> Result<Duration> {
        let placeholder_path = self.path.with_extension("reopen-placeholder");
        if placeholder_path.exists() {
            std::fs::remove_dir_all(&placeholder_path)?;
        }
        let placeholder = Self::open_environment(&placeholder_path, 1 << 20)?;
        let (forward, reverse, resources, metadata) = Self::open_databases(&placeholder)?;
        self.forward = forward;
        self.reverse = reverse;
        self.resources = resources;
        self.metadata = metadata;
        let old = std::mem::replace(&mut self.environment, placeholder);
        old.prepare_for_closing().wait();

        let started = Instant::now();
        let environment = Self::open_environment(&self.path, self.map_size)?;
        let (forward, reverse, resources, metadata) = Self::open_databases(&environment)?;
        self.forward = forward;
        self.reverse = reverse;
        self.resources = resources;
        self.metadata = metadata;
        let placeholder = std::mem::replace(&mut self.environment, environment);
        placeholder.prepare_for_closing().wait();
        let elapsed = started.elapsed();
        std::fs::remove_dir_all(placeholder_path)?;
        Ok(elapsed)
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
        let mut transaction = self.environment.write_txn()?;
        self.metadata.put(
            &mut transaction,
            &b"latest_revision"[..],
            latest.to_be_bytes().as_slice(),
        )?;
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
        let mut transaction = self.environment.write_txn()?;
        for (record, created) in deletes {
            let deleted = revision.to_be_bytes();
            self.forward.put(
                &mut transaction,
                forward_key(*record, *created).as_slice(),
                deleted.as_slice(),
            )?;
            self.reverse.put(
                &mut transaction,
                reverse_key(*record, *created).as_slice(),
                deleted.as_slice(),
            )?;
        }
        for (record, created) in touches {
            let live = LIVE.to_be_bytes();
            self.forward.put(
                &mut transaction,
                forward_key(*record, *created).as_slice(),
                live.as_slice(),
            )?;
            self.reverse.put(
                &mut transaction,
                reverse_key(*record, *created).as_slice(),
                live.as_slice(),
            )?;
            self.resources.put(
                &mut transaction,
                resource_key(*record, *created).as_slice(),
                live.as_slice(),
            )?;
        }
        self.metadata.put(
            &mut transaction,
            &b"latest_revision"[..],
            revision.to_be_bytes().as_slice(),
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
        let transaction = self.environment.read_txn()?;
        Ok(self.forward.len(&transaction)?)
    }

    fn flush(&self) -> Result<()> {
        self.environment.force_sync()?;
        Ok(())
    }

    fn path(&self) -> &Path {
        &self.path
    }
}
