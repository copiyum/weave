mod lmdb;
mod redb_store;
mod sqlite;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use weave_core::{
    AuthorizationRevision, EntityRef, EvaluationError, ModelId, Name, RelationshipReader,
    RelationshipTuple, Revision, TenantId,
};

use crate::dataset::Record;

pub use lmdb::LmdbStore;
pub use redb_store::RedbStore;
pub use sqlite::SqliteStore;

pub trait BenchStore: RelationshipReader + Send + Sync + Sized + 'static {
    const NAME: &'static str;

    fn create(path: &Path, maximum_records: u64) -> Result<Self>;
    fn reopen(&mut self) -> Result<Duration>;
    fn load_range(&self, start: u64, end: u64, batch_size: usize) -> Result<Duration>;
    fn apply(
        &self,
        deletes: &[(Record, u64)],
        touches: &[(Record, u64)],
        revision: u64,
    ) -> Result<()>;
    fn reverse_relation(
        &self,
        tenant: &TenantId,
        subject: &EntityRef,
        resource_type: &Name,
        relation: &Name,
        revision: Revision,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError>;
    fn count_versions(&self) -> Result<u64>;
    fn flush(&self) -> Result<()>;
    fn path(&self) -> &Path;

    fn disk_bytes(&self) -> Result<u64> {
        recursive_size(self.path())
    }
}

pub fn database_error(error: impl std::fmt::Display) -> EvaluationError {
    EvaluationError::store_unavailable(format!("storage benchmark backend failed: {error}"))
}

pub fn validate_revision(
    latest: u64,
    model: ModelId,
    revision: AuthorizationRevision,
) -> Result<Revision, EvaluationError> {
    if revision.model() != model {
        return Err(EvaluationError::model_mismatch(
            "benchmark revision uses a different authorization model",
        ));
    }
    if revision.relationships().as_u64() <= latest {
        let relationships = revision.relationships();
        Ok(relationships)
    } else {
        Err(EvaluationError::revision_unavailable(format!(
            "revision {revision} is newer than r{latest}"
        )))
    }
}

pub fn unsupported_relationship_read() -> EvaluationError {
    EvaluationError::store_unavailable(
        "relationship enumeration is outside the storage bake-off workload",
    )
}

fn recursive_size(path: &Path) -> Result<u64> {
    if path.is_file() {
        return Ok(fs::metadata(path)?.len());
    }
    let mut size = 0;
    if path.exists() {
        for entry in fs::read_dir(path)? {
            let child: PathBuf = entry?.path();
            size += recursive_size(&child)?;
        }
    }
    Ok(size)
}
