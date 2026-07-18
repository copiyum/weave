use std::collections::BTreeSet;

use crate::domain::{
    ContextValue, EntityRef, RelationshipTuple, RequestContext, Revision, TenantId,
};
use crate::error::{EvaluationError, EvaluationErrorKind, InputError, InputErrorKind, ReadError};
use crate::model::{AuthIr, IrExpression, Name};

/// Read-only relationship port consumed by the semantic evaluator.
pub trait RelationshipReader {
    /// Returns the latest coherent snapshot available to this reader.
    fn latest_revision(&self) -> Result<Revision, ReadError>;

    /// Reads one resource relation at an exact snapshot.
    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
        revision: Revision,
    ) -> Result<Vec<RelationshipTuple>, ReadError>;

    /// Lists resource identities known at an exact snapshot.
    fn list_resources(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        revision: Revision,
    ) -> Result<Vec<EntityRef>, ReadError>;
}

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
    /// Bounded condition operations evaluated.
    pub condition_fuel: usize,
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

    /// Replaces the request-scoped typed context.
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

    /// Replaces the request-scoped typed context.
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

/// Pure evaluator over one compiled model and one relationship reader.
pub struct Evaluator<'model, Reader> {
    model: &'model AuthIr,
    reader: Reader,
    limits: EvaluationLimits,
}

impl<'model, Reader: RelationshipReader> Evaluator<'model, Reader> {
    /// Creates an evaluator with explicit safety limits.
    #[must_use]
    pub const fn new(model: &'model AuthIr, reader: Reader, limits: EvaluationLimits) -> Self {
        Self {
            model,
            reader,
            limits,
        }
    }

    /// Evaluates a request at the reader's latest coherent snapshot.
    pub fn check_latest(&self, request: &CheckRequest) -> Result<Decision, EvaluationError> {
        self.check(request, self.reader.latest_revision()?)
    }

    /// Returns the newest coherent snapshot advertised by the reader.
    pub fn latest_revision(&self) -> Result<Revision, EvaluationError> {
        self.reader.latest_revision().map_err(EvaluationError::from)
    }

    /// Evaluates a request at one exact relationship snapshot.
    pub fn check(
        &self,
        request: &CheckRequest,
        revision: Revision,
    ) -> Result<Decision, EvaluationError> {
        self.validate_check(request)?;
        let mut state = EvaluationState::new(self.limits);
        let partial = self.evaluate_named(
            request,
            request.resource(),
            request.permission(),
            revision,
            0,
            &mut BTreeSet::new(),
            &mut state,
        )?;
        Ok(Decision {
            outcome: partial.outcome,
            revision,
            witness: partial.witness,
            witness_truncated: state.witness_truncated,
            cost: state.cost,
        })
    }

    /// Evaluates a request and returns the same bounded evidence carried by a decision.
    pub fn explain(
        &self,
        request: &CheckRequest,
        revision: Revision,
    ) -> Result<Decision, EvaluationError> {
        self.check(request, revision)
    }

    /// Evaluates a batch at one exact snapshot, preserving request order.
    pub fn batch_check(
        &self,
        requests: &[CheckRequest],
        revision: Revision,
    ) -> Result<Vec<Decision>, EvaluationError> {
        requests
            .iter()
            .map(|request| self.check(request, revision))
            .collect()
    }

    /// Lists visible resources by evaluating every known object at one snapshot.
    pub fn list_objects(
        &self,
        request: &ListObjectsRequest,
        revision: Revision,
    ) -> Result<ListPage, EvaluationError> {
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
        if !entity_type.permissions().contains_key(&request.permission) {
            return Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!(
                    "unknown permission `{}.{}`",
                    request.object_type, request.permission
                ),
            ));
        }

        let mut resources =
            self.reader
                .list_resources(&request.tenant, &request.object_type, revision)?;
        resources.sort_by(|left, right| left.id().cmp(right.id()));
        resources.dedup();

        // ponytail: full scanning is the correct MVP baseline; add reverse indexes only
        // when list benchmarks show the cardinality ceiling.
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
            if self.check(&check, revision)?.allowed() {
                allowed.push(check.resource);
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
        revision: Revision,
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
            self.evaluate_relation(request, resource, name, revision, depth, stack, state)
        } else if let Some(expression) = expression {
            self.evaluate_expression(
                request,
                resource,
                expression,
                revision,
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
        revision: Revision,
        depth: usize,
        stack: &mut BTreeSet<EvaluationKey>,
        state: &mut EvaluationState,
    ) -> Result<PartialDecision, EvaluationError> {
        state.enter(depth)?;
        match expression {
            IrExpression::Relation(name) => {
                self.evaluate_relation(request, resource, name, revision, depth, stack, state)
            }
            IrExpression::Permission(name) => {
                self.evaluate_named(request, resource, name, revision, depth, stack, state)
            }
            IrExpression::Condition { name, .. } => {
                state.cost.condition_fuel = state.cost.condition_fuel.saturating_add(1);
                let condition = self.model.conditions().get(name).ok_or_else(|| {
                    EvaluationError::new(
                        EvaluationErrorKind::InvalidRequest,
                        format!("compiled condition `{name}` is unavailable"),
                    )
                })?;
                match request.context().get(condition.field()) {
                    Some(ContextValue::Bool(value)) if *value == condition.expected() => {
                        Ok(PartialDecision::allow(Vec::new()))
                    }
                    Some(ContextValue::Bool(_)) => Ok(PartialDecision::deny()),
                    Some(_) => Err(EvaluationError::new(
                        EvaluationErrorKind::InvalidRequest,
                        format!(
                            "context field `{}.{}` has the wrong scalar type",
                            condition.context(),
                            condition.field()
                        ),
                    )),
                    None => Ok(PartialDecision::indeterminate()),
                }
            }
            IrExpression::TraverseRelation { relation, target }
            | IrExpression::TraversePermission { relation, target } => self.evaluate_traversal(
                request, resource, relation, target, revision, depth, stack, state,
            ),
            IrExpression::Union(children) => {
                let mut indeterminate = false;
                for child in children {
                    let decision = self.evaluate_expression(
                        request,
                        resource,
                        child,
                        revision,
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
                        revision,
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
                    revision,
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
                    revision,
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
        revision: Revision,
        depth: usize,
        stack: &mut BTreeSet<EvaluationKey>,
        state: &mut EvaluationState,
    ) -> Result<PartialDecision, EvaluationError> {
        let mut tuples =
            self.reader
                .read_relation(request.tenant(), resource, relation, revision)?;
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
                    revision,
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
        revision: Revision,
        depth: usize,
        stack: &mut BTreeSet<EvaluationKey>,
        state: &mut EvaluationState,
    ) -> Result<PartialDecision, EvaluationError> {
        let mut tuples =
            self.reader
                .read_relation(request.tenant(), resource, relation, revision)?;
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
                revision,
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
                condition_fuel: 0,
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
