use std::collections::BTreeSet;

use crate::domain::{EntityRef, RelationshipTuple, RequestContext, Revision, TenantId};
use crate::error::{EvaluationError, EvaluationErrorKind, InputError, InputErrorKind};
use crate::model::{AuthIr, EntityType, IrExpression, Name};
use crate::storage::{RelationshipReader, RelationshipSnapshot};

/// Hard bounds applied to every embedded evaluation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EvaluationLimits {
    /// Maximum nested relation/permission evaluation depth.
    pub max_depth: usize,
    /// Maximum evaluator states and tuple candidates visited.
    pub max_work: usize,
    /// Maximum relationship tuples returned in an allow witness.
    pub max_witness_tuples: usize,
    /// Maximum list page size accepted by the embedded API.
    pub max_page_size: usize,
}

impl Default for EvaluationLimits {
    fn default() -> Self {
        Self {
            max_depth: 32,
            max_work: 10_000,
            max_witness_tuples: 64,
            max_page_size: 1_000,
        }
    }
}

/// Canonical decision outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The requested permission was established.
    Allow,
    /// Complete evaluation found no grant or an exclusion applied.
    Deny,
    /// Evaluation lacked required context or another mandatory input.
    Indeterminate,
}

/// Deterministic work counters produced with a decision.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EvaluationCost {
    /// Evaluator states and tuple candidates visited.
    pub work: usize,
    /// Relationship tuples read from the adapter.
    pub tuples_read: usize,
    /// Deepest recursive evaluation level reached.
    pub max_depth: usize,
}

/// One completed authorization decision with bounded allow evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Decision {
    outcome: Outcome,
    revision: Revision,
    witness: Vec<RelationshipTuple>,
    witness_truncated: bool,
    cost: EvaluationCost,
}

impl Decision {
    /// Returns the canonical outcome.
    #[must_use]
    pub const fn outcome(&self) -> Outcome {
        self.outcome
    }

    /// Returns true only for an explicit allow outcome.
    #[must_use]
    pub const fn allowed(&self) -> bool {
        matches!(self.outcome, Outcome::Allow)
    }

    /// Returns the exact relationship snapshot used by the evaluator.
    #[must_use]
    pub const fn revision(&self) -> Revision {
        self.revision
    }

    /// Returns the bounded relationship path establishing an allow.
    #[must_use]
    pub fn witness(&self) -> &[RelationshipTuple] {
        &self.witness
    }

    /// Reports whether additional witness tuples were omitted.
    #[must_use]
    pub const fn witness_truncated(&self) -> bool {
        self.witness_truncated
    }

    /// Returns deterministic evaluator work counters.
    #[must_use]
    pub const fn cost(&self) -> EvaluationCost {
        self.cost
    }
}

/// Validated request for one permission decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckRequest {
    tenant: TenantId,
    subject: EntityRef,
    permission: Name,
    resource: EntityRef,
    context: RequestContext,
}

impl CheckRequest {
    /// Creates a check request with principal and resource entity references.
    pub fn new(
        tenant: TenantId,
        subject: EntityRef,
        permission: impl Into<String>,
        resource: EntityRef,
    ) -> Result<Self, InputError> {
        if subject.relation().is_some() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a check subject must be a concrete entity",
            ));
        }
        if resource.relation().is_some() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a check resource must be a concrete entity",
            ));
        }
        Ok(Self {
            tenant,
            subject,
            permission: Name::new(permission.into())?,
            resource,
            context: RequestContext::new(),
        })
    }

    /// Replaces the request-scoped boolean context.
    #[must_use]
    pub fn with_context(mut self, context: RequestContext) -> Self {
        self.context = context;
        self
    }

    /// Returns the tenant boundary.
    #[must_use]
    pub const fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    /// Returns the concrete principal.
    #[must_use]
    pub const fn subject(&self) -> &EntityRef {
        &self.subject
    }

    /// Returns the requested permission.
    #[must_use]
    pub const fn permission(&self) -> &Name {
        &self.permission
    }

    /// Returns the concrete resource.
    #[must_use]
    pub const fn resource(&self) -> &EntityRef {
        &self.resource
    }

    /// Returns request-scoped condition inputs.
    #[must_use]
    pub const fn context(&self) -> &RequestContext {
        &self.context
    }
}

/// Snapshot-bound cursor used by the embedded list API.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListCursor {
    revision: Revision,
    last_id: String,
    tenant: TenantId,
    subject: EntityRef,
    permission: Name,
    object_type: Name,
}

impl ListCursor {
    /// Reconstructs a cursor at an SDK or process boundary.
    pub fn new(
        revision: Revision,
        last_id: impl Into<String>,
        tenant: TenantId,
        subject: EntityRef,
        permission: impl Into<String>,
        object_type: impl Into<String>,
    ) -> Result<Self, InputError> {
        let last_id = last_id.into();
        if !(1..=512).contains(&last_id.chars().count()) {
            return Err(InputError::new(
                InputErrorKind::InvalidEntityId,
                "cursor last identifier must contain between 1 and 512 characters",
            ));
        }
        if subject.relation().is_some() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a cursor subject must be a concrete entity",
            ));
        }
        Ok(Self {
            revision,
            last_id,
            tenant,
            subject,
            permission: Name::new(permission.into())?,
            object_type: Name::new(object_type.into())?,
        })
    }

    /// Returns the exact snapshot bound to this cursor.
    #[must_use]
    pub const fn revision(&self) -> Revision {
        self.revision
    }

    /// Returns the last emitted external resource identifier.
    #[must_use]
    pub fn last_id(&self) -> &str {
        &self.last_id
    }

    /// Returns the cursor tenant boundary.
    #[must_use]
    pub const fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    /// Returns the concrete subject bound to the cursor.
    #[must_use]
    pub const fn subject(&self) -> &EntityRef {
        &self.subject
    }

    /// Returns the permission bound to the cursor.
    #[must_use]
    pub const fn permission(&self) -> &Name {
        &self.permission
    }

    /// Returns the resource type bound to the cursor.
    #[must_use]
    pub const fn object_type(&self) -> &Name {
        &self.object_type
    }
}

/// Validated `ListObjects` request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListObjectsRequest {
    tenant: TenantId,
    subject: EntityRef,
    permission: Name,
    object_type: Name,
    page_size: usize,
    cursor: Option<ListCursor>,
    context: RequestContext,
}

impl ListObjectsRequest {
    /// Creates an exact-snapshot list request.
    pub fn new(
        tenant: TenantId,
        subject: EntityRef,
        permission: impl Into<String>,
        object_type: impl Into<String>,
        page_size: usize,
        cursor: Option<ListCursor>,
    ) -> Result<Self, InputError> {
        if subject.relation().is_some() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a list subject must be a concrete entity",
            ));
        }
        if page_size == 0 {
            return Err(InputError::new(
                InputErrorKind::InvalidEntityId,
                "list page size must be greater than zero",
            ));
        }
        Ok(Self {
            tenant,
            subject,
            permission: Name::new(permission.into())?,
            object_type: Name::new(object_type.into())?,
            page_size,
            cursor,
            context: RequestContext::new(),
        })
    }

    /// Replaces the request-scoped boolean context.
    #[must_use]
    pub fn with_context(mut self, context: RequestContext) -> Self {
        self.context = context;
        self
    }
}

/// One deterministic page of resources visible to a subject.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListPage {
    objects: Vec<EntityRef>,
    next_cursor: Option<ListCursor>,
    revision: Revision,
}

impl ListPage {
    /// Returns resources ordered by external identifier.
    #[must_use]
    pub fn objects(&self) -> &[EntityRef] {
        &self.objects
    }

    /// Returns a cursor for the same snapshot when another page exists.
    #[must_use]
    pub const fn next_cursor(&self) -> Option<&ListCursor> {
        self.next_cursor.as_ref()
    }

    /// Returns the exact snapshot used for every decision in the page.
    #[must_use]
    pub const fn revision(&self) -> Revision {
        self.revision
    }
}

/// Pure evaluator over one compiled model and an exact-revision relationship store.
pub struct Evaluator<'model> {
    model: &'model AuthIr,
    store: &'model dyn RelationshipReader,
    limits: EvaluationLimits,
}

impl<'model> Evaluator<'model> {
    /// Creates an evaluator with explicit safety limits.
    #[must_use]
    pub const fn new(
        model: &'model AuthIr,
        store: &'model dyn RelationshipReader,
        limits: EvaluationLimits,
    ) -> Self {
        Self {
            model,
            store,
            limits,
        }
    }

    /// Evaluates a request at the store's latest coherent snapshot.
    pub fn check_latest(&self, request: &CheckRequest) -> Result<Decision, EvaluationError> {
        self.check(request, self.store.latest_revision()?)
    }

    /// Returns the newest coherent snapshot retained by the store.
    pub fn latest_revision(&self) -> Result<Revision, EvaluationError> {
        self.store.latest_revision()
    }

    /// Evaluates a request at one exact relationship snapshot.
    pub fn check(
        &self,
        request: &CheckRequest,
        revision: Revision,
    ) -> Result<Decision, EvaluationError> {
        let snapshot = self.store.snapshot(revision)?;
        self.check_snapshot(request, snapshot.as_ref())
    }

    fn check_snapshot(
        &self,
        request: &CheckRequest,
        snapshot: &dyn RelationshipSnapshot,
    ) -> Result<Decision, EvaluationError> {
        self.validate_check(request)?;
        let mut state = EvaluationState::new(self.limits);
        let partial = self.evaluate_named(
            request,
            request.resource(),
            request.permission(),
            snapshot,
            0,
            &mut BTreeSet::new(),
            &mut state,
        )?;
        Ok(Decision {
            outcome: partial.outcome,
            revision: snapshot.revision(),
            witness: partial.witness,
            witness_truncated: state.witness_truncated,
            cost: state.cost,
        })
    }

    /// Evaluates a batch at one exact snapshot, preserving request order.
    pub fn batch_check(
        &self,
        requests: &[CheckRequest],
        revision: Revision,
    ) -> Result<Vec<Decision>, EvaluationError> {
        let snapshot = self.store.snapshot(revision)?;
        requests
            .iter()
            .map(|request| self.check_snapshot(request, snapshot.as_ref()))
            .collect()
    }

    /// Lists visible resources by evaluating every known object at one snapshot.
    pub fn list_objects(
        &self,
        request: &ListObjectsRequest,
        revision: Revision,
    ) -> Result<ListPage, EvaluationError> {
        let snapshot = self.store.snapshot(revision)?;
        if request.page_size > self.limits.max_page_size {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                format!(
                    "page size {} exceeds limit {}",
                    request.page_size, self.limits.max_page_size
                ),
            ));
        }
        if let Some(cursor) = &request.cursor {
            if cursor.revision != revision {
                return Err(EvaluationError::new(
                    EvaluationErrorKind::InvalidRequest,
                    "list cursor belongs to a different snapshot",
                ));
            }
            if cursor.tenant != request.tenant
                || cursor.subject != request.subject
                || cursor.permission != request.permission
                || cursor.object_type != request.object_type
            {
                return Err(EvaluationError::new(
                    EvaluationErrorKind::InvalidRequest,
                    "list cursor belongs to a different query",
                ));
            }
        }

        let entity_type = self
            .model
            .types()
            .get(&request.object_type)
            .ok_or_else(|| {
                EvaluationError::new(
                    EvaluationErrorKind::InvalidRequest,
                    format!("unknown object type `{}`", request.object_type),
                )
            })?;
        let expression = entity_type
            .permissions()
            .get(&request.permission)
            .ok_or_else(|| {
                EvaluationError::new(
                    EvaluationErrorKind::InvalidRequest,
                    format!(
                        "unknown permission `{}.{}`",
                        request.object_type, request.permission
                    ),
                )
            })?;

        let indexed_relations =
            direct_candidate_relations(expression, entity_type, &mut BTreeSet::new());
        let indexed = match indexed_relations {
            Some(relations) => snapshot.list_resources_by_subject(
                &request.tenant,
                &request.object_type,
                &relations.into_iter().collect::<Vec<_>>(),
                &request.subject,
            )?,
            None => None,
        };
        let mut resources = match indexed {
            Some(resources) => resources,
            None => snapshot.list_resources(&request.tenant, &request.object_type)?,
        };
        resources.sort_by(|left, right| left.id().cmp(right.id()));
        resources.dedup();

        let mut allowed = Vec::new();
        for resource in resources {
            if request
                .cursor
                .as_ref()
                .is_some_and(|cursor| resource.id() <= cursor.last_id.as_str())
            {
                continue;
            }
            let check = CheckRequest {
                tenant: request.tenant.clone(),
                subject: request.subject.clone(),
                permission: request.permission.clone(),
                resource,
                context: request.context.clone(),
            };
            if self.check_snapshot(&check, snapshot.as_ref())?.allowed() {
                allowed.push(check.resource);
                if allowed.len() > request.page_size {
                    break;
                }
            }
        }

        let has_more = allowed.len() > request.page_size;
        allowed.truncate(request.page_size);
        let next_cursor = if has_more {
            allowed.last().map(|resource| ListCursor {
                revision,
                last_id: resource.id().to_owned(),
                tenant: request.tenant.clone(),
                subject: request.subject.clone(),
                permission: request.permission.clone(),
                object_type: request.object_type.clone(),
            })
        } else {
            None
        };

        Ok(ListPage {
            objects: allowed,
            next_cursor,
            revision,
        })
    }

    fn validate_check(&self, request: &CheckRequest) -> Result<(), EvaluationError> {
        let entity_type = self
            .model
            .types()
            .get(request.resource().kind())
            .ok_or_else(|| {
                EvaluationError::new(
                    EvaluationErrorKind::InvalidRequest,
                    format!("unknown resource type `{}`", request.resource().kind()),
                )
            })?;
        if entity_type.permissions().contains_key(request.permission()) {
            Ok(())
        } else {
            Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!(
                    "unknown permission `{}.{}`",
                    request.resource().kind(),
                    request.permission()
                ),
            ))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_named(
        &self,
        request: &CheckRequest,
        resource: &EntityRef,
        name: &Name,
        snapshot: &dyn RelationshipSnapshot,
        depth: usize,
        stack: &mut BTreeSet<EvaluationKey>,
        state: &mut EvaluationState,
    ) -> Result<PartialDecision, EvaluationError> {
        state.enter(depth)?;
        let entity_type = self.model.types().get(resource.kind()).ok_or_else(|| {
            EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!("unknown traversed type `{}`", resource.kind()),
            )
        })?;

        let is_relation = entity_type.relations().contains_key(name);
        let expression = entity_type.permissions().get(name);
        if !is_relation && expression.is_none() {
            return Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!("unknown symbol `{}.{name}`", resource.kind()),
            ));
        }
        let key = EvaluationKey {
            resource: resource.clone(),
            name: name.clone(),
            subject: request.subject.clone(),
        };
        if !stack.insert(key.clone()) {
            return Ok(PartialDecision::deny());
        }
        let decision = if is_relation {
            self.evaluate_relation(request, resource, name, snapshot, depth, stack, state)
        } else if let Some(expression) = expression {
            self.evaluate_expression(
                request,
                resource,
                expression,
                snapshot,
                depth + 1,
                stack,
                state,
            )
        } else {
            Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!("unknown symbol `{}.{name}`", resource.kind()),
            ))
        };
        stack.remove(&key);
        decision
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_expression(
        &self,
        request: &CheckRequest,
        resource: &EntityRef,
        expression: &IrExpression,
        snapshot: &dyn RelationshipSnapshot,
        depth: usize,
        stack: &mut BTreeSet<EvaluationKey>,
        state: &mut EvaluationState,
    ) -> Result<PartialDecision, EvaluationError> {
        state.enter(depth)?;
        match expression {
            IrExpression::Relation(name) => {
                self.evaluate_relation(request, resource, name, snapshot, depth, stack, state)
            }
            IrExpression::Permission(name) => {
                self.evaluate_named(request, resource, name, snapshot, depth, stack, state)
            }
            IrExpression::Condition { name, .. } => {
                let condition = self.model.conditions().get(name).ok_or_else(|| {
                    EvaluationError::new(
                        EvaluationErrorKind::InvalidRequest,
                        format!("compiled condition `{name}` is unavailable"),
                    )
                })?;
                match request.context().get(condition.field()) {
                    Some(value) if value == condition.expected() => {
                        Ok(PartialDecision::allow(Vec::new()))
                    }
                    Some(_) => Ok(PartialDecision::deny()),
                    None => Ok(PartialDecision::indeterminate()),
                }
            }
            IrExpression::TraverseRelation { relation, target }
            | IrExpression::TraversePermission { relation, target } => self.evaluate_traversal(
                request, resource, relation, target, snapshot, depth, stack, state,
            ),
            IrExpression::Union(children) => {
                let mut indeterminate = false;
                for child in children {
                    let decision = self.evaluate_expression(
                        request,
                        resource,
                        child,
                        snapshot,
                        depth + 1,
                        stack,
                        state,
                    )?;
                    match decision.outcome {
                        Outcome::Allow => return Ok(decision),
                        Outcome::Indeterminate => indeterminate = true,
                        Outcome::Deny => {}
                    }
                }
                Ok(if indeterminate {
                    PartialDecision::indeterminate()
                } else {
                    PartialDecision::deny()
                })
            }
            IrExpression::Intersection(children) => {
                let mut witness = Vec::new();
                let mut indeterminate = false;
                for child in children {
                    let decision = self.evaluate_expression(
                        request,
                        resource,
                        child,
                        snapshot,
                        depth + 1,
                        stack,
                        state,
                    )?;
                    match decision.outcome {
                        Outcome::Deny => return Ok(PartialDecision::deny()),
                        Outcome::Indeterminate => indeterminate = true,
                        Outcome::Allow => state.extend_witness(&mut witness, decision.witness),
                    }
                }
                Ok(if indeterminate {
                    PartialDecision::indeterminate()
                } else {
                    PartialDecision::allow(witness)
                })
            }
            IrExpression::Exclusion(base, subtract) => {
                let base = self.evaluate_expression(
                    request,
                    resource,
                    base,
                    snapshot,
                    depth + 1,
                    stack,
                    state,
                )?;
                if base.outcome != Outcome::Allow {
                    return Ok(base);
                }
                let subtract = self.evaluate_expression(
                    request,
                    resource,
                    subtract,
                    snapshot,
                    depth + 1,
                    stack,
                    state,
                )?;
                Ok(match subtract.outcome {
                    Outcome::Allow => PartialDecision::deny(),
                    Outcome::Deny => base,
                    Outcome::Indeterminate => PartialDecision::indeterminate(),
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_relation(
        &self,
        request: &CheckRequest,
        resource: &EntityRef,
        relation: &Name,
        snapshot: &dyn RelationshipSnapshot,
        depth: usize,
        stack: &mut BTreeSet<EvaluationKey>,
        state: &mut EvaluationState,
    ) -> Result<PartialDecision, EvaluationError> {
        let mut tuples = snapshot.read_relation(request.tenant(), resource, relation)?;
        tuples.sort();
        state.cost.tuples_read = state.cost.tuples_read.saturating_add(tuples.len());

        let mut indeterminate = false;
        for tuple in tuples {
            state.consume_work()?;
            if tuple.tenant() != request.tenant()
                || tuple.resource() != resource
                || tuple.relation() != relation
            {
                continue;
            }
            if tuple.subject().relation().is_none() && tuple.subject() == request.subject() {
                return Ok(PartialDecision::allow(state.single_witness(tuple)));
            }
            if let Some(subject_relation) = tuple.subject().relation() {
                let decision = self.evaluate_named(
                    request,
                    &tuple.subject().without_relation(),
                    subject_relation,
                    snapshot,
                    depth + 1,
                    stack,
                    state,
                )?;
                match decision.outcome {
                    Outcome::Allow => {
                        let mut witness = state.single_witness(tuple);
                        state.extend_witness(&mut witness, decision.witness);
                        return Ok(PartialDecision::allow(witness));
                    }
                    Outcome::Indeterminate => indeterminate = true,
                    Outcome::Deny => {}
                }
            }
        }

        Ok(if indeterminate {
            PartialDecision::indeterminate()
        } else {
            PartialDecision::deny()
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_traversal(
        &self,
        request: &CheckRequest,
        resource: &EntityRef,
        relation: &Name,
        target: &Name,
        snapshot: &dyn RelationshipSnapshot,
        depth: usize,
        stack: &mut BTreeSet<EvaluationKey>,
        state: &mut EvaluationState,
    ) -> Result<PartialDecision, EvaluationError> {
        let mut tuples = snapshot.read_relation(request.tenant(), resource, relation)?;
        tuples.sort();
        state.cost.tuples_read = state.cost.tuples_read.saturating_add(tuples.len());

        for tuple in tuples {
            state.consume_work()?;
            if tuple.subject().relation().is_some() {
                continue;
            }
            let decision = self.evaluate_named(
                request,
                tuple.subject(),
                target,
                snapshot,
                depth + 1,
                stack,
                state,
            )?;
            if decision.outcome == Outcome::Allow {
                let mut witness = state.single_witness(tuple);
                state.extend_witness(&mut witness, decision.witness);
                return Ok(PartialDecision::allow(witness));
            }
        }
        Ok(PartialDecision::deny())
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct EvaluationKey {
    resource: EntityRef,
    name: Name,
    subject: EntityRef,
}

fn direct_candidate_relations(
    expression: &IrExpression,
    entity_type: &EntityType,
    visiting: &mut BTreeSet<Name>,
) -> Option<BTreeSet<Name>> {
    match expression {
        IrExpression::Relation(name) => {
            let relation = entity_type.relations().get(name)?;
            if relation
                .subjects()
                .iter()
                .any(|subject| subject.relation().is_some())
            {
                None
            } else {
                Some([name.clone()].into_iter().collect())
            }
        }
        IrExpression::Permission(name) => {
            if !visiting.insert(name.clone()) {
                return None;
            }
            let result = entity_type
                .permissions()
                .get(name)
                .and_then(|nested| direct_candidate_relations(nested, entity_type, visiting));
            visiting.remove(name);
            result
        }
        IrExpression::Union(children) => {
            let mut candidates = BTreeSet::new();
            for child in children {
                candidates.extend(direct_candidate_relations(child, entity_type, visiting)?);
            }
            Some(candidates)
        }
        IrExpression::Intersection(children) => children
            .iter()
            .filter_map(|child| direct_candidate_relations(child, entity_type, visiting))
            .min_by_key(BTreeSet::len),
        IrExpression::Exclusion(base, _) => direct_candidate_relations(base, entity_type, visiting),
        IrExpression::Condition { .. }
        | IrExpression::TraverseRelation { .. }
        | IrExpression::TraversePermission { .. } => None,
    }
}

struct EvaluationState {
    limits: EvaluationLimits,
    cost: EvaluationCost,
    witness_truncated: bool,
}

impl EvaluationState {
    const fn new(limits: EvaluationLimits) -> Self {
        Self {
            limits,
            cost: EvaluationCost {
                work: 0,
                tuples_read: 0,
                max_depth: 0,
            },
            witness_truncated: false,
        }
    }

    fn enter(&mut self, depth: usize) -> Result<(), EvaluationError> {
        if depth > self.limits.max_depth {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                format!("evaluation depth exceeds {}", self.limits.max_depth),
            ));
        }
        self.cost.max_depth = self.cost.max_depth.max(depth);
        self.consume_work()
    }

    fn consume_work(&mut self) -> Result<(), EvaluationError> {
        self.cost.work = self.cost.work.saturating_add(1);
        if self.cost.work > self.limits.max_work {
            Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                format!("evaluation work exceeds {}", self.limits.max_work),
            ))
        } else {
            Ok(())
        }
    }

    fn extend_witness(
        &mut self,
        destination: &mut Vec<RelationshipTuple>,
        source: Vec<RelationshipTuple>,
    ) {
        let available = self
            .limits
            .max_witness_tuples
            .saturating_sub(destination.len());
        if source.len() > available {
            self.witness_truncated = true;
        }
        destination.extend(source.into_iter().take(available));
    }

    fn single_witness(&mut self, tuple: RelationshipTuple) -> Vec<RelationshipTuple> {
        if self.limits.max_witness_tuples == 0 {
            self.witness_truncated = true;
            Vec::new()
        } else {
            vec![tuple]
        }
    }
}

struct PartialDecision {
    outcome: Outcome,
    witness: Vec<RelationshipTuple>,
}

impl PartialDecision {
    const fn deny() -> Self {
        Self {
            outcome: Outcome::Deny,
            witness: Vec::new(),
        }
    }

    const fn indeterminate() -> Self {
        Self {
            outcome: Outcome::Indeterminate,
            witness: Vec::new(),
        }
    }

    const fn allow(witness: Vec<RelationshipTuple>) -> Self {
        Self {
            outcome: Outcome::Allow,
            witness,
        }
    }
}
