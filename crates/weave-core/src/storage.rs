//! Read contract for exact-revision relationship storage.

use crate::{
    AuthorizationRevision, EntityRef, EvaluationError, Name, RelationshipFilter, RelationshipTuple,
    TenantId,
};

/// Opens coherent relationship snapshots for authorization evaluation.
pub trait RelationshipReader: Sync {
    /// Returns the newest completely committed revision.
    fn latest_revision(&self) -> Result<AuthorizationRevision, EvaluationError>;

    /// Opens one exact revision for the full lifetime of an evaluation.
    fn snapshot(
        &self,
        revision: AuthorizationRevision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError>;
}

/// One coherent, immutable relationship view.
///
/// Implementations should keep the underlying read transaction short-lived:
/// one snapshot is opened per public evaluator operation and dropped when that
/// operation returns.
pub trait RelationshipSnapshot {
    /// Returns the exact revision represented by this view.
    fn revision(&self) -> AuthorizationRevision;

    /// Returns up to `limit` tuples for one resource relation.
    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError>;

    /// Uses a reverse index to find resources directly related to one subject.
    ///
    /// `None` means the backend has no suitable index. `Some` must contain up
    /// to `limit` matching resources for all supplied relations.
    fn list_resources_by_subject(
        &self,
        _tenant: &TenantId,
        _resource_type: &Name,
        _relations: &[Name],
        _subject: &EntityRef,
        _limit: usize,
    ) -> Result<Option<Vec<EntityRef>>, EvaluationError> {
        Ok(None)
    }

    /// Reads one deterministic page of stored relationships at this snapshot.
    fn read_relationships(
        &self,
        filter: &RelationshipFilter,
        after: Option<&RelationshipTuple>,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError>;
}
