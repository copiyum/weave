//! Read contract for exact-revision relationship storage.

use crate::{EntityRef, EvaluationError, Name, RelationshipTuple, Revision, TenantId};

/// Opens coherent relationship snapshots for authorization evaluation.
pub trait RelationshipReader: Sync {
    /// Returns the newest completely committed revision.
    fn latest_revision(&self) -> Result<Revision, EvaluationError>;

    /// Opens one exact revision for the full lifetime of an evaluation.
    fn snapshot(
        &self,
        revision: Revision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError>;
}

/// One coherent, immutable relationship view.
///
/// Implementations should keep the underlying read transaction short-lived:
/// one snapshot is opened per public evaluator operation and dropped when that
/// operation returns.
pub trait RelationshipSnapshot {
    /// Returns the exact revision represented by this view.
    fn revision(&self) -> Revision;

    /// Returns every tuple for one resource relation.
    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError>;

    /// Returns known resources of one type.
    fn list_resources(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
    ) -> Result<Vec<EntityRef>, EvaluationError>;

    /// Uses a reverse index to find resources directly related to one subject.
    ///
    /// `None` means the backend has no suitable index and the evaluator must
    /// fall back to scanning known resources. `Some` must be complete for all
    /// supplied relations.
    fn list_resources_by_subject(
        &self,
        _tenant: &TenantId,
        _resource_type: &Name,
        _relations: &[Name],
        _subject: &EntityRef,
    ) -> Result<Option<Vec<EntityRef>>, EvaluationError> {
        Ok(None)
    }
}
