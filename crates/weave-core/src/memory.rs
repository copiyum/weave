//! Exact-snapshot in-memory relationship storage.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::sync::{Arc, RwLock};

use crate::{
    AuthIr, AuthorizationRevision, EntityRef, EvaluationError, EvaluationErrorKind, InputError,
    ModelCompatibilityReport, ModelId, Mutation, Name, RelationshipFilter, RelationshipReader,
    RelationshipSnapshot, RelationshipTuple, Revision, TenantId,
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
    /// A writer tried to mutate a store activated for another model.
    ModelMismatch,
    /// The store advanced beyond a caller's optimistic precondition.
    RevisionConflict {
        /// Revision required by the caller.
        expected: AuthorizationRevision,
        /// Revision active when the write acquired the lock.
        actual: AuthorizationRevision,
    },
    /// An atomic write exceeds the backend safety bound.
    BatchTooLarge,
}

impl Display for MemoryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTuple(error) => Display::fmt(error, formatter),
            Self::RevisionExhausted => formatter.write_str("relationship revision exhausted"),
            Self::LockPoisoned => formatter.write_str("relationship store lock is poisoned"),
            Self::ModelMismatch => {
                formatter.write_str("authorization model does not match the store's active model")
            }
            Self::RevisionConflict { expected, actual } => write!(
                formatter,
                "authorization revision conflict: expected `{expected}`, actual `{actual}`"
            ),
            Self::BatchTooLarge => write!(
                formatter,
                "mutation batch exceeds limit {}",
                crate::MAX_WRITE_BATCH
            ),
        }
    }
}

impl Error for MemoryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidTuple(error) => Some(error),
            Self::RevisionExhausted
            | Self::LockPoisoned
            | Self::ModelMismatch
            | Self::RevisionConflict { .. }
            | Self::BatchTooLarge => None,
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
    /// Creates an empty store at revision `r0` for one immutable model.
    #[must_use]
    pub fn new(model: &AuthIr) -> Self {
        let mut snapshots = BTreeMap::new();
        snapshots.insert(
            Revision::INITIAL,
            Arc::new(SnapshotState {
                model: model.id(),
                tuples: BTreeSet::new(),
                forward: BTreeMap::new(),
                reverse: BTreeMap::new(),
            }),
        );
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
    pub fn write(
        &self,
        model: &AuthIr,
        mutations: &[Mutation],
    ) -> Result<AuthorizationRevision, MemoryError> {
        self.write_if(model, None, mutations)
    }

    /// Applies a batch only if the exact authorization revision still matches.
    pub fn write_if(
        &self,
        model: &AuthIr,
        expected: Option<AuthorizationRevision>,
        mutations: &[Mutation],
    ) -> Result<AuthorizationRevision, MemoryError> {
        if mutations.len() > crate::MAX_WRITE_BATCH {
            return Err(MemoryError::BatchTooLarge);
        }
        for mutation in mutations {
            model.validate_tuple(mutation.tuple())?;
        }

        let mut state = self.state.write().map_err(|_| MemoryError::LockPoisoned)?;
        let current = state
            .snapshots
            .get(&state.latest)
            .ok_or(MemoryError::LockPoisoned)?;
        if current.model != model.id() {
            return Err(MemoryError::ModelMismatch);
        }
        let actual = AuthorizationRevision::new(current.model, state.latest);
        if let Some(expected) = expected {
            if expected != actual {
                return Err(MemoryError::RevisionConflict { expected, actual });
            }
        }
        let mut next_snapshot = current.as_ref().clone();
        let mut changed = false;

        for mutation in mutations {
            changed |= match mutation {
                Mutation::Touch(tuple) => next_snapshot.insert(tuple.clone()),
                Mutation::Delete(tuple) => next_snapshot.remove(tuple),
            };
        }

        if !changed {
            return Ok(AuthorizationRevision::new(model.id(), state.latest));
        }

        let next_value = state
            .latest
            .as_u64()
            .checked_add(1)
            .ok_or(MemoryError::RevisionExhausted)?;
        let next_revision = Revision::from_u64(next_value);
        state.snapshots.insert(
            next_revision,
            Arc::new(SnapshotState {
                model: model.id(),
                ..next_snapshot
            }),
        );
        state.latest = next_revision;
        Ok(AuthorizationRevision::new(model.id(), next_revision))
    }

    /// Validates live tuples and activates a model at one exact expected revision.
    pub fn activate_model(
        &self,
        model: &AuthIr,
        expected: AuthorizationRevision,
    ) -> Result<AuthorizationRevision, MemoryError> {
        let mut state = self.state.write().map_err(|_| MemoryError::LockPoisoned)?;
        let current = state
            .snapshots
            .get(&state.latest)
            .ok_or(MemoryError::LockPoisoned)?
            .clone();
        let actual = AuthorizationRevision::new(current.model, state.latest);
        if expected != actual {
            return Err(MemoryError::RevisionConflict { expected, actual });
        }
        if current.model == model.id() {
            return Ok(actual);
        }
        for tuple in &current.tuples {
            model.validate_tuple(tuple)?;
        }
        let next = state
            .latest
            .as_u64()
            .checked_add(1)
            .ok_or(MemoryError::RevisionExhausted)?;
        let revision = Revision::from_u64(next);
        state.snapshots.insert(
            revision,
            Arc::new(SnapshotState {
                model: model.id(),
                ..current.as_ref().clone()
            }),
        );
        state.latest = revision;
        Ok(AuthorizationRevision::new(model.id(), revision))
    }

    /// Validates a candidate model without changing the active snapshot.
    pub fn activation_dry_run(
        &self,
        model: &AuthIr,
    ) -> Result<ModelCompatibilityReport, MemoryError> {
        let state = self.state.read().map_err(|_| MemoryError::LockPoisoned)?;
        let current = state
            .snapshots
            .get(&state.latest)
            .ok_or(MemoryError::LockPoisoned)?;
        let mut shapes = BTreeMap::new();
        for tuple in &current.tuples {
            *shapes
                .entry((
                    tuple.resource().kind().clone(),
                    tuple.relation().clone(),
                    tuple.subject().kind().clone(),
                    tuple.subject().relation().cloned(),
                ))
                .or_insert(0_u64) += 1;
        }
        let mut report = ModelCompatibilityReport {
            checked_shapes: shapes.len() as u64,
            checked_tuples: current.tuples.len() as u64,
            incompatible_tuples: 0,
            samples: Vec::new(),
        };
        for ((resource, relation, subject, subject_relation), count) in shapes {
            if model
                .validate_tuple_shape(&resource, &relation, &subject, subject_relation.as_ref())
                .is_err()
            {
                report.incompatible_tuples = report.incompatible_tuples.saturating_add(count);
                if report.samples.len() < 16 {
                    report.samples.push(format!(
                        "{resource}.{relation} <- {subject}{}",
                        subject_relation
                            .as_ref()
                            .map_or_else(String::new, |name| format!("#{name}"))
                    ));
                }
            }
        }
        Ok(report)
    }

    /// Lists model activations retained by immutable memory snapshots.
    pub fn model_history(&self) -> Result<Vec<(Revision, ModelId)>, MemoryError> {
        let state = self.state.read().map_err(|_| MemoryError::LockPoisoned)?;
        let mut history = Vec::new();
        for (revision, snapshot) in &state.snapshots {
            if history
                .last()
                .is_none_or(|(_, model)| *model != snapshot.model)
            {
                history.push((*revision, snapshot.model));
            }
        }
        Ok(history)
    }

    fn snapshot(
        &self,
        revision: AuthorizationRevision,
    ) -> Result<Arc<SnapshotState>, EvaluationError> {
        let state = self.state.read().map_err(|_| {
            EvaluationError::new(
                EvaluationErrorKind::StoreUnavailable,
                "relationship store lock is poisoned",
            )
        })?;
        let snapshot = state
            .snapshots
            .get(&revision.relationships())
            .cloned()
            .ok_or_else(|| {
                EvaluationError::new(
                    EvaluationErrorKind::RevisionUnavailable,
                    format!("relationship revision `{revision}` is unavailable"),
                )
            })?;
        if snapshot.model != revision.model() {
            return Err(EvaluationError::new(
                EvaluationErrorKind::ModelMismatch,
                "authorization revision model does not match its relationship snapshot",
            ));
        }
        Ok(snapshot)
    }

    fn latest_revision_inner(&self) -> Result<AuthorizationRevision, EvaluationError> {
        let state = self.state.read().map_err(|_| {
            EvaluationError::new(
                EvaluationErrorKind::StoreUnavailable,
                "relationship store lock is poisoned",
            )
        })?;
        let snapshot = state.snapshots.get(&state.latest).ok_or_else(|| {
            EvaluationError::store_unavailable("latest in-memory snapshot is missing")
        })?;
        Ok(AuthorizationRevision::new(snapshot.model, state.latest))
    }

    fn read_relation_at(
        snapshot: &SnapshotState,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        let key = ForwardKey {
            tenant: tenant.clone(),
            resource: resource.clone(),
            relation: relation.clone(),
        };
        Ok(snapshot.forward.get(&key).map_or_else(Vec::new, |tuples| {
            tuples.iter().take(limit).cloned().collect()
        }))
    }
}

impl RelationshipReader for MemoryStore {
    fn latest_revision(&self) -> Result<AuthorizationRevision, EvaluationError> {
        self.latest_revision_inner()
    }

    fn snapshot(
        &self,
        revision: AuthorizationRevision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError> {
        Ok(Box::new(MemorySnapshot {
            revision,
            state: self.snapshot(revision)?,
        }))
    }
}

struct MemorySnapshot {
    revision: AuthorizationRevision,
    state: Arc<SnapshotState>,
}

impl RelationshipSnapshot for MemorySnapshot {
    fn revision(&self) -> AuthorizationRevision {
        self.revision
    }

    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        MemoryStore::read_relation_at(&self.state, tenant, resource, relation, limit)
    }

    fn list_resources_by_subject(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        relations: &[Name],
        subject: &EntityRef,
        limit: usize,
    ) -> Result<Option<Vec<EntityRef>>, EvaluationError> {
        let wildcard = EntityRef::wildcard(subject.kind().as_str()).map_err(|error| {
            EvaluationError::new(EvaluationErrorKind::InvalidRequest, error.to_string())
        })?;
        Ok(Some(
            relations
                .iter()
                .flat_map(|relation| {
                    [subject, &wildcard].into_iter().filter_map(|candidate| {
                        self.state.reverse.get(&ReverseKey {
                            tenant: tenant.clone(),
                            subject: candidate.clone(),
                            resource_type: resource_type.clone(),
                            relation: relation.clone(),
                        })
                    })
                })
                .flat_map(BTreeSet::iter)
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(limit)
                .collect(),
        ))
    }

    fn read_relationships(
        &self,
        filter: &RelationshipFilter,
        after: Option<&RelationshipTuple>,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        Ok(self
            .state
            .tuples
            .iter()
            .filter(|tuple| filter.matches(tuple))
            .filter(|tuple| after.is_none_or(|after| *tuple > after))
            .take(limit)
            .cloned()
            .collect())
    }
}

struct State {
    latest: Revision,
    // ponytail: full immutable snapshot copies make MVCC obviously correct for
    // the MVP; replace with tuple validity ranges only after benchmark evidence.
    snapshots: BTreeMap<Revision, Arc<SnapshotState>>,
}

#[derive(Clone)]
struct SnapshotState {
    model: ModelId,
    tuples: BTreeSet<RelationshipTuple>,
    forward: BTreeMap<ForwardKey, BTreeSet<RelationshipTuple>>,
    reverse: BTreeMap<ReverseKey, BTreeSet<EntityRef>>,
}

impl SnapshotState {
    fn insert(&mut self, tuple: RelationshipTuple) -> bool {
        if !self.tuples.insert(tuple.clone()) {
            return false;
        }
        self.forward
            .entry(ForwardKey::from_tuple(&tuple))
            .or_default()
            .insert(tuple.clone());
        self.reverse
            .entry(ReverseKey::from_tuple(&tuple))
            .or_default()
            .insert(tuple.resource().clone());
        true
    }

    fn remove(&mut self, tuple: &RelationshipTuple) -> bool {
        if !self.tuples.remove(tuple) {
            return false;
        }
        remove_set_value(&mut self.forward, &ForwardKey::from_tuple(tuple), tuple);
        remove_set_value(
            &mut self.reverse,
            &ReverseKey::from_tuple(tuple),
            tuple.resource(),
        );
        true
    }
}

fn remove_set_value<K: Ord, V: Ord>(index: &mut BTreeMap<K, BTreeSet<V>>, key: &K, value: &V) {
    if let Some(values) = index.get_mut(key) {
        values.remove(value);
        if values.is_empty() {
            index.remove(key);
        }
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct ForwardKey {
    tenant: TenantId,
    resource: EntityRef,
    relation: Name,
}

impl ForwardKey {
    fn from_tuple(tuple: &RelationshipTuple) -> Self {
        Self {
            tenant: tuple.tenant().clone(),
            resource: tuple.resource().clone(),
            relation: tuple.relation().clone(),
        }
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct ReverseKey {
    tenant: TenantId,
    subject: EntityRef,
    resource_type: Name,
    relation: Name,
}

impl ReverseKey {
    fn from_tuple(tuple: &RelationshipTuple) -> Self {
        Self {
            tenant: tuple.tenant().clone(),
            subject: tuple.subject().clone(),
            resource_type: tuple.resource().kind().clone(),
            relation: tuple.relation().clone(),
        }
    }
}
