//! Exact-snapshot in-memory relationship storage.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::sync::{Arc, RwLock};

use crate::{
    AuthIr, EntityRef, EvaluationError, EvaluationErrorKind, InputError, Mutation, Name,
    RelationshipReader, RelationshipSnapshot, RelationshipTuple, Revision, TenantId,
};

/// Failure while validating or atomically applying in-memory mutations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MemoryError {
    /// A tuple does not conform to the compiled model.
    InvalidTuple(InputError),
    /// The monotonic revision counter cannot advance further.
    RevisionExhausted,
    /// A previous panic poisoned the store lock.
    LockPoisoned,
}

impl Display for MemoryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTuple(error) => Display::fmt(error, formatter),
            Self::RevisionExhausted => formatter.write_str("relationship revision exhausted"),
            Self::LockPoisoned => formatter.write_str("relationship store lock is poisoned"),
        }
    }
}

impl Error for MemoryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidTuple(error) => Some(error),
            Self::RevisionExhausted | Self::LockPoisoned => None,
        }
    }
}

impl From<InputError> for MemoryError {
    fn from(error: InputError) -> Self {
        Self::InvalidTuple(error)
    }
}

/// Thread-safe relationship store retaining exact immutable snapshots.
pub struct MemoryStore {
    state: RwLock<State>,
}

impl MemoryStore {
    /// Creates an empty store at revision `r0`.
    #[must_use]
    pub fn new() -> Self {
        let mut snapshots = BTreeMap::new();
        snapshots.insert(Revision::INITIAL, Arc::new(BTreeSet::new()));
        Self {
            state: RwLock::new(State {
                latest: Revision::INITIAL,
                snapshots,
            }),
        }
    }

    /// Validates and atomically applies a mutation batch.
    ///
    /// A no-op batch returns the current revision rather than publishing a new
    /// snapshot.
    pub fn write(&self, model: &AuthIr, mutations: &[Mutation]) -> Result<Revision, MemoryError> {
        for mutation in mutations {
            model.validate_tuple(mutation.tuple())?;
        }

        let mut state = self.state.write().map_err(|_| MemoryError::LockPoisoned)?;
        let current = state
            .snapshots
            .get(&state.latest)
            .ok_or(MemoryError::LockPoisoned)?;
        let mut next_snapshot = current.as_ref().clone();
        let mut changed = false;

        for mutation in mutations {
            changed |= match mutation {
                Mutation::Touch(tuple) => next_snapshot.insert(tuple.clone()),
                Mutation::Delete(tuple) => next_snapshot.remove(tuple),
            };
        }

        if !changed {
            return Ok(state.latest);
        }

        let next_value = state
            .latest
            .as_u64()
            .checked_add(1)
            .ok_or(MemoryError::RevisionExhausted)?;
        let next_revision = Revision::from_u64(next_value);
        state
            .snapshots
            .insert(next_revision, Arc::new(next_snapshot));
        state.latest = next_revision;
        Ok(next_revision)
    }

    fn snapshot(
        &self,
        revision: Revision,
    ) -> Result<Arc<BTreeSet<RelationshipTuple>>, EvaluationError> {
        let state = self.state.read().map_err(|_| {
            EvaluationError::new(
                EvaluationErrorKind::StoreUnavailable,
                "relationship store lock is poisoned",
            )
        })?;
        state.snapshots.get(&revision).cloned().ok_or_else(|| {
            EvaluationError::new(
                EvaluationErrorKind::RevisionUnavailable,
                format!("relationship revision `{revision}` is unavailable"),
            )
        })
    }

    fn latest_revision_inner(&self) -> Result<Revision, EvaluationError> {
        let state = self.state.read().map_err(|_| {
            EvaluationError::new(
                EvaluationErrorKind::StoreUnavailable,
                "relationship store lock is poisoned",
            )
        })?;
        Ok(state.latest)
    }

    fn read_relation_at(
        snapshot: &BTreeSet<RelationshipTuple>,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        Ok(snapshot
            .iter()
            .filter(|tuple| {
                tuple.tenant() == tenant
                    && tuple.resource() == resource
                    && tuple.relation() == relation
            })
            .cloned()
            .collect())
    }

    fn list_resources_at(
        snapshot: &BTreeSet<RelationshipTuple>,
        tenant: &TenantId,
        resource_type: &Name,
    ) -> Result<Vec<EntityRef>, EvaluationError> {
        Ok(snapshot
            .iter()
            .filter(|tuple| tuple.tenant() == tenant && tuple.resource().kind() == resource_type)
            .map(|tuple| tuple.resource().clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }
}

impl RelationshipReader for MemoryStore {
    fn latest_revision(&self) -> Result<Revision, EvaluationError> {
        self.latest_revision_inner()
    }

    fn snapshot(
        &self,
        revision: Revision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError> {
        Ok(Box::new(MemorySnapshot {
            revision,
            tuples: self.snapshot(revision)?,
        }))
    }
}

struct MemorySnapshot {
    revision: Revision,
    tuples: Arc<BTreeSet<RelationshipTuple>>,
}

impl RelationshipSnapshot for MemorySnapshot {
    fn revision(&self) -> Revision {
        self.revision
    }

    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        MemoryStore::read_relation_at(&self.tuples, tenant, resource, relation)
    }

    fn list_resources(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
    ) -> Result<Vec<EntityRef>, EvaluationError> {
        MemoryStore::list_resources_at(&self.tuples, tenant, resource_type)
    }

    fn list_resources_by_subject(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        relations: &[Name],
        subject: &EntityRef,
    ) -> Result<Option<Vec<EntityRef>>, EvaluationError> {
        Ok(Some(
            self.tuples
                .iter()
                .filter(|tuple| {
                    tuple.tenant() == tenant
                        && tuple.resource().kind() == resource_type
                        && relations.contains(tuple.relation())
                        && tuple.subject() == subject
                })
                .map(|tuple| tuple.resource().clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        ))
    }
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

struct State {
    latest: Revision,
    // ponytail: full immutable snapshot copies make MVCC obviously correct for
    // the MVP; replace with tuple validity ranges only after benchmark evidence.
    snapshots: BTreeMap<Revision, Arc<BTreeSet<RelationshipTuple>>>,
}
