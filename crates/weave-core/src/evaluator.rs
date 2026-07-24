use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::contextual::ContextualSnapshot;
use crate::domain::{
    AuthorizationRevision, EntityRef, RelationshipTuple, RequestContext, TenantId,
};
use crate::error::{EvaluationError, EvaluationErrorKind, InputError, InputErrorKind};
use crate::model::{AuthIr, IrExpression, Name, SubjectType};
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
    /// Maximum tuples accepted by one atomic management operation.
    pub max_write_batch: usize,
    /// Maximum request-scoped relationship tuples.
    pub max_contextual_tuples: usize,
}

impl Default for EvaluationLimits {
    fn default() -> Self {
        Self {
            max_depth: 32,
            max_work: 10_000,
            max_witness_tuples: 64,
            max_page_size: 1_000,
            max_write_batch: 1_000,
            max_contextual_tuples: 1_000,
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
    revision: AuthorizationRevision,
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
    pub const fn revision(&self) -> AuthorizationRevision {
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
    contextual_tuples: Vec<RelationshipTuple>,
    correlation_id: Option<String>,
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
        if subject.is_wildcard() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a check subject must be concrete",
            ));
        }
        if resource.relation().is_some() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a check resource must be a concrete entity",
            ));
        }
        if resource.is_wildcard() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a check resource must be concrete",
            ));
        }
        Ok(Self {
            tenant,
            subject,
            permission: Name::new(permission.into())?,
            resource,
            context: RequestContext::new(),
            contextual_tuples: Vec::new(),
            correlation_id: None,
        })
    }

    /// Replaces the request-scoped boolean context.
    #[must_use]
    pub fn with_context(mut self, context: RequestContext) -> Self {
        self.context = context;
        self
    }

    /// Replaces bounded request-scoped relationship tuples.
    #[must_use]
    pub fn with_contextual_tuples(mut self, tuples: Vec<RelationshipTuple>) -> Self {
        self.contextual_tuples = tuples;
        self
    }

    /// Attaches a caller-owned identifier that is not part of authorization semantics.
    pub fn with_correlation_id(mut self, id: impl Into<String>) -> Result<Self, InputError> {
        let id = id.into();
        if id.is_empty() || id.chars().count() > 128 {
            return Err(InputError::new(
                InputErrorKind::InvalidEntityId,
                "correlation ID must contain between 1 and 128 characters",
            ));
        }
        self.correlation_id = Some(id);
        Ok(self)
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

    /// Returns request-scoped relationship tuples.
    #[must_use]
    pub fn contextual_tuples(&self) -> &[RelationshipTuple] {
        &self.contextual_tuples
    }

    /// Returns the optional caller-owned correlation identifier.
    #[must_use]
    pub fn correlation_id(&self) -> Option<&str> {
        self.correlation_id.as_deref()
    }
}

/// One independently evaluated item from a coherent batch snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchResult {
    correlation_id: Option<String>,
    result: Result<Decision, EvaluationError>,
}

impl BatchResult {
    /// Returns the optional caller-owned correlation identifier.
    #[must_use]
    pub fn correlation_id(&self) -> Option<&str> {
        self.correlation_id.as_deref()
    }

    /// Returns this item's decision or stable evaluation error.
    pub const fn result(&self) -> &Result<Decision, EvaluationError> {
        &self.result
    }

    /// Consumes the item and returns its decision or error.
    pub fn into_result(self) -> Result<Decision, EvaluationError> {
        self.result
    }
}

/// Snapshot-bound cursor used by the embedded list API.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListCursor {
    revision: AuthorizationRevision,
    last_id: String,
    tenant: TenantId,
    subject: EntityRef,
    permission: Name,
    object_type: Name,
}

impl ListCursor {
    /// Reconstructs a cursor at an SDK or process boundary.
    pub fn new(
        revision: AuthorizationRevision,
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
    pub const fn revision(&self) -> AuthorizationRevision {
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
    contextual_tuples: Vec<RelationshipTuple>,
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
        if subject.is_wildcard() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a list subject must be concrete",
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
            contextual_tuples: Vec::new(),
        })
    }

    /// Replaces the request-scoped boolean context.
    #[must_use]
    pub fn with_context(mut self, context: RequestContext) -> Self {
        self.context = context;
        self
    }

    /// Replaces bounded request-scoped relationship tuples.
    #[must_use]
    pub fn with_contextual_tuples(mut self, tuples: Vec<RelationshipTuple>) -> Self {
        self.contextual_tuples = tuples;
        self
    }
}

/// One deterministic page of resources visible to a subject.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListPage {
    objects: Vec<EntityRef>,
    next_cursor: Option<ListCursor>,
    revision: AuthorizationRevision,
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
    pub const fn revision(&self) -> AuthorizationRevision {
        self.revision
    }
}

/// Snapshot-bound cursor for `ListSubjects`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListSubjectsCursor {
    revision: AuthorizationRevision,
    last_id: String,
    tenant: TenantId,
    resource: EntityRef,
    permission: Name,
    subject_type: Name,
    wildcard: bool,
}

impl ListSubjectsCursor {
    /// Creates a cursor bound to one exact inverse lookup.
    pub fn new(
        revision: AuthorizationRevision,
        last_id: impl Into<String>,
        tenant: TenantId,
        resource: EntityRef,
        permission: impl Into<String>,
        subject_type: impl Into<String>,
        wildcard: bool,
    ) -> Result<Self, InputError> {
        Ok(Self {
            revision,
            last_id: last_id.into(),
            tenant,
            resource,
            permission: Name::new(permission.into())?,
            subject_type: Name::new(subject_type.into())?,
            wildcard,
        })
    }

    /// Returns the exact snapshot revision.
    #[must_use]
    pub const fn revision(&self) -> AuthorizationRevision {
        self.revision
    }

    /// Returns the final identifier from the previous page.
    #[must_use]
    pub fn last_id(&self) -> &str {
        &self.last_id
    }

    /// Returns the tenant bound to the cursor.
    #[must_use]
    pub const fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    /// Returns the resource bound to the cursor.
    #[must_use]
    pub const fn resource(&self) -> &EntityRef {
        &self.resource
    }

    /// Returns the permission bound to the cursor.
    #[must_use]
    pub const fn permission(&self) -> &Name {
        &self.permission
    }

    /// Returns the subject type bound to the cursor.
    #[must_use]
    pub const fn subject_type(&self) -> &Name {
        &self.subject_type
    }

    /// Returns whether this cursor pages wildcard exclusions.
    #[must_use]
    pub const fn wildcard(&self) -> bool {
        self.wildcard
    }
}

/// Validated inverse permission lookup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListSubjectsRequest {
    tenant: TenantId,
    resource: EntityRef,
    permission: Name,
    subject_type: Name,
    page_size: usize,
    cursor: Option<ListSubjectsCursor>,
    context: RequestContext,
    contextual_tuples: Vec<RelationshipTuple>,
}

impl ListSubjectsRequest {
    /// Creates a paged inverse permission lookup.
    pub fn new(
        tenant: TenantId,
        resource: EntityRef,
        permission: impl Into<String>,
        subject_type: impl Into<String>,
        page_size: usize,
        cursor: Option<ListSubjectsCursor>,
    ) -> Result<Self, InputError> {
        if resource.relation().is_some() || resource.is_wildcard() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a listSubjects resource must be concrete",
            ));
        }
        if page_size == 0 {
            return Err(InputError::new(
                InputErrorKind::InvalidEntityId,
                "listSubjects page size must be greater than zero",
            ));
        }
        Ok(Self {
            tenant,
            resource,
            permission: Name::new(permission.into())?,
            subject_type: Name::new(subject_type.into())?,
            page_size,
            cursor,
            context: RequestContext::new(),
            contextual_tuples: Vec::new(),
        })
    }

    /// Replaces request-scoped boolean context.
    #[must_use]
    pub fn with_context(mut self, context: RequestContext) -> Self {
        self.context = context;
        self
    }

    /// Replaces bounded request-scoped relationship tuples.
    #[must_use]
    pub fn with_contextual_tuples(mut self, tuples: Vec<RelationshipTuple>) -> Self {
        self.contextual_tuples = tuples;
        self
    }
}

/// One deterministic page of concrete subjects or wildcard exclusions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListSubjectsPage {
    wildcard: bool,
    subjects: Vec<EntityRef>,
    next_cursor: Option<ListSubjectsCursor>,
    revision: AuthorizationRevision,
}

impl ListSubjectsPage {
    /// Returns whether the listed subjects are exclusions from a wildcard grant.
    #[must_use]
    pub const fn wildcard(&self) -> bool {
        self.wildcard
    }

    /// Returns concrete subjects, or exclusions when `wildcard` is true.
    #[must_use]
    pub fn subjects(&self) -> &[EntityRef] {
        &self.subjects
    }

    /// Returns the next snapshot-bound cursor.
    #[must_use]
    pub const fn next_cursor(&self) -> Option<&ListSubjectsCursor> {
        self.next_cursor.as_ref()
    }

    /// Returns the exact snapshot revision.
    #[must_use]
    pub const fn revision(&self) -> AuthorizationRevision {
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
    pub fn latest_revision(&self) -> Result<AuthorizationRevision, EvaluationError> {
        self.store.latest_revision()
    }

    /// Evaluates a request at one exact relationship snapshot.
    pub fn check(
        &self,
        request: &CheckRequest,
        revision: AuthorizationRevision,
    ) -> Result<Decision, EvaluationError> {
        self.validate_revision(revision)?;
        let snapshot = self.store.snapshot(revision)?;
        self.check_snapshot(request, snapshot.as_ref())
    }

    fn check_snapshot(
        &self,
        request: &CheckRequest,
        snapshot: &dyn RelationshipSnapshot,
    ) -> Result<Decision, EvaluationError> {
        self.validate_contextual(request.tenant(), request.contextual_tuples())?;
        let snapshot = ContextualSnapshot::new(snapshot, request.contextual_tuples());
        let mut state = EvaluationState::new(self.limits);
        let partial = self.evaluate_snapshot(request, &snapshot, &mut state)?;
        Ok(Decision {
            outcome: partial.outcome,
            revision: snapshot.revision(),
            witness: partial.witness,
            witness_truncated: state.witness_truncated,
            cost: state.cost,
        })
    }

    fn evaluate_snapshot(
        &self,
        request: &CheckRequest,
        snapshot: &dyn RelationshipSnapshot,
        state: &mut EvaluationState,
    ) -> Result<PartialDecision, EvaluationError> {
        self.validate_check(request)?;
        let partial = self.evaluate_named(
            request,
            request.resource(),
            request.permission(),
            snapshot,
            0,
            &mut BTreeSet::new(),
            state,
        )?;
        Ok(partial)
    }

    /// Evaluates a batch at one exact snapshot, preserving request order.
    pub fn batch_check(
        &self,
        requests: &[CheckRequest],
        revision: AuthorizationRevision,
    ) -> Result<Vec<BatchResult>, EvaluationError> {
        self.validate_revision(revision)?;
        let snapshot = self.store.snapshot(revision)?;
        Ok(requests
            .iter()
            .map(|request| BatchResult {
                correlation_id: request.correlation_id.clone(),
                result: self.check_snapshot(request, snapshot.as_ref()),
            })
            .collect())
    }

    /// Runs a user-owned assertion corpus against one exact revision.
    pub fn run_assertions(
        &self,
        assertions: &[crate::ModelAssertion],
        revision: AuthorizationRevision,
    ) -> Result<crate::AssertionReport, EvaluationError> {
        self.validate_revision(revision)?;
        let snapshot = self.store.snapshot(revision)?;
        let mut failures = Vec::new();
        for assertion in assertions {
            let actual = self
                .check_snapshot(assertion.request(), snapshot.as_ref())?
                .outcome();
            if actual != assertion.expected() {
                failures.push(crate::AssertionFailure {
                    line: assertion.line(),
                    expected: assertion.expected(),
                    actual,
                });
            }
        }
        Ok(crate::AssertionReport {
            checked: assertions.len(),
            failures,
        })
    }

    /// Lists visible resources from bounded reverse-index candidates at one snapshot.
    pub fn list_objects(
        &self,
        request: &ListObjectsRequest,
        revision: AuthorizationRevision,
    ) -> Result<ListPage, EvaluationError> {
        self.validate_revision(revision)?;
        let snapshot = self.store.snapshot(revision)?;
        self.validate_contextual(&request.tenant, &request.contextual_tuples)?;
        let snapshot = ContextualSnapshot::new(snapshot.as_ref(), &request.contextual_tuples);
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

        let mut planner = CandidatePlanner::new(self.model, &snapshot, request, self.limits);
        let mut resources: Vec<EntityRef> =
            match planner.expression(&request.object_type, expression)? {
                Candidates::Indexed(resources) => resources.into_iter().collect(),
                Candidates::All => {
                    return Err(EvaluationError::new(
                        EvaluationErrorKind::UnindexedList,
                        format!(
                            "permission `{}.{}` can grant without an indexed relationship",
                            request.object_type, request.permission
                        ),
                    ));
                }
            };
        let planner_work = planner.work();
        resources.sort_by(|left, right| left.id().cmp(right.id()));
        resources.dedup();

        let mut allowed = Vec::new();
        let mut state = EvaluationState::new(self.limits);
        state.cost.work = planner_work;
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
                contextual_tuples: request.contextual_tuples.clone(),
                correlation_id: None,
            };
            if self
                .evaluate_snapshot(&check, &snapshot, &mut state)?
                .outcome
                == Outcome::Allow
            {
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

    /// Lists concrete subjects, or wildcard exclusions, for one permission.
    pub fn list_subjects(
        &self,
        request: &ListSubjectsRequest,
        revision: AuthorizationRevision,
    ) -> Result<ListSubjectsPage, EvaluationError> {
        self.validate_revision(revision)?;
        if request.page_size > self.limits.max_page_size {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                format!(
                    "page size {} exceeds limit {}",
                    request.page_size, self.limits.max_page_size
                ),
            ));
        }
        if !self.model.types().contains_key(&request.subject_type) {
            return Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!("unknown subject type `{}`", request.subject_type),
            ));
        }
        let resource_type = self
            .model
            .types()
            .get(request.resource.kind())
            .ok_or_else(|| {
                EvaluationError::new(
                    EvaluationErrorKind::InvalidRequest,
                    format!("unknown resource type `{}`", request.resource.kind()),
                )
            })?;
        if !resource_type
            .permissions()
            .contains_key(&request.permission)
        {
            return Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!(
                    "unknown permission `{}.{}`",
                    request.resource.kind(),
                    request.permission
                ),
            ));
        }
        if request.cursor.as_ref().is_some_and(|cursor| {
            cursor.revision != revision
                || cursor.tenant != request.tenant
                || cursor.resource != request.resource
                || cursor.permission != request.permission
                || cursor.subject_type != request.subject_type
        }) {
            return Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                "listSubjects cursor belongs to a different query",
            ));
        }

        let snapshot = self.store.snapshot(revision)?;
        self.validate_contextual(&request.tenant, &request.contextual_tuples)?;
        let snapshot = ContextualSnapshot::new(snapshot.as_ref(), &request.contextual_tuples);
        let mut planner = SubjectPlanner::new(self.model, &snapshot, request, self.limits);
        let candidates = planner.named(&request.resource, &request.permission, 0)?;
        let (wildcard, subjects) = candidates.into_page_values();
        if request
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.wildcard != wildcard)
        {
            return Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                "listSubjects cursor mode does not match the result",
            ));
        }
        let mut subjects = subjects
            .into_iter()
            .filter(|subject| {
                request
                    .cursor
                    .as_ref()
                    .is_none_or(|cursor| subject.id() > cursor.last_id.as_str())
            })
            .take(request.page_size.saturating_add(1))
            .collect::<Vec<_>>();
        let has_more = subjects.len() > request.page_size;
        subjects.truncate(request.page_size);
        let next_cursor = has_more.then(|| {
            subjects.last().map(|subject| ListSubjectsCursor {
                revision,
                last_id: subject.id().to_owned(),
                tenant: request.tenant.clone(),
                resource: request.resource.clone(),
                permission: request.permission.clone(),
                subject_type: request.subject_type.clone(),
                wildcard,
            })
        });
        Ok(ListSubjectsPage {
            wildcard,
            subjects,
            next_cursor: next_cursor.flatten(),
            revision,
        })
    }

    fn validate_contextual(
        &self,
        tenant: &TenantId,
        tuples: &[RelationshipTuple],
    ) -> Result<(), EvaluationError> {
        if tuples.len() > self.limits.max_contextual_tuples {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                format!(
                    "contextual tuple count {} exceeds limit {}",
                    tuples.len(),
                    self.limits.max_contextual_tuples
                ),
            ));
        }
        for tuple in tuples {
            if tuple.tenant() != tenant {
                return Err(EvaluationError::new(
                    EvaluationErrorKind::InvalidRequest,
                    "contextual tuple belongs to a different tenant",
                ));
            }
            self.model.validate_tuple(tuple).map_err(|error| {
                EvaluationError::new(EvaluationErrorKind::InvalidRequest, error.to_string())
            })?;
        }
        Ok(())
    }

    fn validate_revision(&self, revision: AuthorizationRevision) -> Result<(), EvaluationError> {
        if revision.model() == self.model.id() {
            Ok(())
        } else {
            Err(EvaluationError::new(
                EvaluationErrorKind::ModelMismatch,
                format!(
                    "authorization revision uses model `{}`, but evaluator uses `{}`",
                    revision.model(),
                    self.model.id()
                ),
            ))
        }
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
        let remaining = state.remaining_work();
        let mut tuples = snapshot.read_relation(
            request.tenant(),
            resource,
            relation,
            remaining.saturating_add(1),
        )?;
        if tuples.len() > remaining {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                "relation fanout exceeds the configured work limit",
            ));
        }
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
            if tuple.subject().relation().is_none()
                && (tuple.subject() == request.subject()
                    || (tuple.subject().is_wildcard()
                        && tuple.subject().kind() == request.subject().kind()))
            {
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
        let remaining = state.remaining_work();
        let mut tuples = snapshot.read_relation(
            request.tenant(),
            resource,
            relation,
            remaining.saturating_add(1),
        )?;
        if tuples.len() > remaining {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                "relation fanout exceeds the configured work limit",
            ));
        }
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

#[derive(Clone, Debug, Eq, PartialEq)]
enum Candidates {
    Indexed(BTreeSet<EntityRef>),
    All,
}

impl Candidates {
    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::All, _) | (_, Self::All) => Self::All,
            (Self::Indexed(mut left), Self::Indexed(right)) => {
                left.extend(right);
                Self::Indexed(left)
            }
        }
    }

    fn intersection(self, other: Self) -> Self {
        match (self, other) {
            (Self::All, other) | (other, Self::All) => other,
            (Self::Indexed(left), Self::Indexed(right)) => {
                Self::Indexed(left.intersection(&right).cloned().collect())
            }
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct PlanKey {
    entity_type: Name,
    name: Name,
}

struct CandidatePlanner<'a> {
    model: &'a AuthIr,
    snapshot: &'a dyn RelationshipSnapshot,
    request: &'a ListObjectsRequest,
    limits: EvaluationLimits,
    subjects: Option<BTreeSet<EntityRef>>,
    memo: BTreeMap<PlanKey, Candidates>,
    visiting: BTreeSet<PlanKey>,
    work: usize,
}

impl<'a> CandidatePlanner<'a> {
    fn new(
        model: &'a AuthIr,
        snapshot: &'a dyn RelationshipSnapshot,
        request: &'a ListObjectsRequest,
        limits: EvaluationLimits,
    ) -> Self {
        Self {
            model,
            snapshot,
            request,
            limits,
            subjects: None,
            memo: BTreeMap::new(),
            visiting: BTreeSet::new(),
            work: 0,
        }
    }

    const fn work(&self) -> usize {
        self.work
    }

    fn named(&mut self, entity_type: &Name, name: &Name) -> Result<Candidates, EvaluationError> {
        let key = PlanKey {
            entity_type: entity_type.clone(),
            name: name.clone(),
        };
        if self.visiting.contains(&key) {
            return Ok(self
                .memo
                .get(&key)
                .cloned()
                .unwrap_or_else(|| Candidates::Indexed(BTreeSet::new())));
        }
        let definition = self.model.types().get(entity_type).ok_or_else(|| {
            EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!("unknown candidate type `{entity_type}`"),
            )
        })?;
        if definition.relations().contains_key(name) {
            if let Some(cached) = self.memo.get(&key) {
                return Ok(cached.clone());
            }
            let candidates = self.relation(entity_type, name)?;
            self.memo.insert(key, candidates.clone());
            return Ok(candidates);
        }
        let expression = definition.permissions().get(name).cloned().ok_or_else(|| {
            EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!("unknown candidate symbol `{entity_type}.{name}`"),
            )
        })?;
        self.memo
            .entry(key.clone())
            .or_insert_with(|| Candidates::Indexed(BTreeSet::new()));
        self.visiting.insert(key.clone());

        for iteration in 0..=self.limits.max_depth {
            let before = self.memo[&key].clone();
            let computed = self.expression(entity_type, &expression)?;
            let next = before.clone().union(computed);
            self.memo.insert(key.clone(), next.clone());
            if next == before || matches!(next, Candidates::All) {
                self.visiting.remove(&key);
                return Ok(next);
            }
            if iteration == self.limits.max_depth {
                self.visiting.remove(&key);
                return Err(EvaluationError::new(
                    EvaluationErrorKind::BudgetExceeded,
                    "list candidate traversal exceeded maximum depth",
                ));
            }
        }
        self.visiting.remove(&key);
        Ok(self.memo[&key].clone())
    }

    fn expression(
        &mut self,
        entity_type: &Name,
        expression: &IrExpression,
    ) -> Result<Candidates, EvaluationError> {
        match expression {
            IrExpression::Relation(name) | IrExpression::Permission(name) => {
                self.named(entity_type, name)
            }
            IrExpression::Condition { .. } => Ok(Candidates::All),
            IrExpression::TraverseRelation { relation, target }
            | IrExpression::TraversePermission { relation, target } => {
                self.traversal(entity_type, relation, target)
            }
            IrExpression::Union(children) => {
                let mut result = Candidates::Indexed(BTreeSet::new());
                for child in children {
                    result = result.union(self.expression(entity_type, child)?);
                }
                Ok(result)
            }
            IrExpression::Intersection(children) => {
                let mut result = Candidates::All;
                for child in children {
                    result = result.intersection(self.expression(entity_type, child)?);
                }
                Ok(result)
            }
            IrExpression::Exclusion(base, _) => self.expression(entity_type, base),
        }
    }

    fn relation(
        &mut self,
        entity_type: &Name,
        relation: &Name,
    ) -> Result<Candidates, EvaluationError> {
        let shapes = self.model.types()[entity_type].relations()[relation]
            .subjects()
            .to_vec();
        let subjects = self.expanded_subjects()?.clone();
        let mut resources = BTreeSet::new();
        for subject in subjects
            .iter()
            .filter(|subject| shapes.iter().any(|shape| matches_shape(subject, shape)))
        {
            resources.extend(self.reverse(entity_type, relation, subject)?);
        }
        Ok(Candidates::Indexed(resources))
    }

    fn traversal(
        &mut self,
        entity_type: &Name,
        relation: &Name,
        target: &Name,
    ) -> Result<Candidates, EvaluationError> {
        let definition = &self.model.types()[entity_type].relations()[relation];
        let subject_types = definition.subjects().to_vec();
        let mut resources = BTreeSet::new();
        for subject_type in subject_types {
            let targets = self.named(subject_type.kind(), target)?;
            let Candidates::Indexed(targets) = targets else {
                return Ok(Candidates::All);
            };
            for target_resource in targets {
                resources.extend(self.reverse(entity_type, relation, &target_resource)?);
            }
        }
        Ok(Candidates::Indexed(resources))
    }

    fn expanded_subjects(&mut self) -> Result<&BTreeSet<EntityRef>, EvaluationError> {
        if self.subjects.is_none() {
            let userset_relations = self
                .model
                .types()
                .iter()
                .flat_map(|(resource_type, definition)| {
                    definition
                        .relations()
                        .iter()
                        .filter(|(relation, _)| self.userset_is_referenced(resource_type, relation))
                        .map(|(relation, definition)| {
                            (
                                resource_type.clone(),
                                relation.clone(),
                                definition.subjects().to_vec(),
                            )
                        })
                })
                .collect::<Vec<_>>();
            let mut found = BTreeSet::from([self.request.subject.clone()]);
            let mut queue = VecDeque::from([(self.request.subject.clone(), 0_usize)]);
            while let Some((subject, depth)) = queue.pop_front() {
                for (resource_type, relation, shapes) in &userset_relations {
                    if !shapes.iter().any(|shape| matches_shape(&subject, shape)) {
                        continue;
                    }
                    for resource in self.reverse(resource_type, relation, &subject)? {
                        let userset = EntityRef::subject_set(
                            resource.kind().as_str(),
                            resource.id(),
                            relation.as_str(),
                        )
                        .map_err(|error| {
                            EvaluationError::new(
                                EvaluationErrorKind::StoreUnavailable,
                                error.to_string(),
                            )
                        })?;
                        if found.insert(userset.clone()) {
                            if depth >= self.limits.max_depth {
                                return Err(EvaluationError::new(
                                    EvaluationErrorKind::BudgetExceeded,
                                    "subject-set expansion exceeded maximum depth",
                                ));
                            }
                            queue.push_back((userset, depth + 1));
                        }
                    }
                }
            }
            self.subjects = Some(found);
        }
        self.subjects.as_ref().ok_or_else(|| {
            EvaluationError::new(
                EvaluationErrorKind::StoreUnavailable,
                "candidate subject expansion failed",
            )
        })
    }

    fn userset_is_referenced(&self, kind: &Name, relation: &Name) -> bool {
        self.model.types().values().any(|entity_type| {
            entity_type.relations().values().any(|candidate| {
                candidate
                    .subjects()
                    .iter()
                    .any(|subject| subject.kind() == kind && subject.relation() == Some(relation))
            })
        })
    }

    fn reverse(
        &mut self,
        resource_type: &Name,
        relation: &Name,
        subject: &EntityRef,
    ) -> Result<Vec<EntityRef>, EvaluationError> {
        let remaining = self.limits.max_work.saturating_sub(self.work);
        if remaining == 0 {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                "list candidate work exceeds the configured limit",
            ));
        }
        let resources = self
            .snapshot
            .list_resources_by_subject(
                &self.request.tenant,
                resource_type,
                std::slice::from_ref(relation),
                subject,
                remaining.saturating_add(1),
            )?
            .ok_or_else(|| {
                EvaluationError::new(
                    EvaluationErrorKind::UnindexedList,
                    "relationship backend does not provide a reverse index",
                )
            })?;
        if resources.len() > remaining {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                "list candidate work exceeds the configured limit",
            ));
        }
        self.work += resources.len();
        Ok(resources)
    }
}

fn matches_shape(subject: &EntityRef, shape: &SubjectType) -> bool {
    subject.kind() == shape.kind() && subject.relation() == shape.relation()
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SubjectCandidates {
    Finite(BTreeSet<EntityRef>),
    Wildcard(BTreeSet<EntityRef>),
}

impl SubjectCandidates {
    fn empty() -> Self {
        Self::Finite(BTreeSet::new())
    }

    fn one(subject: EntityRef) -> Self {
        Self::Finite(BTreeSet::from([subject]))
    }

    fn wildcard() -> Self {
        Self::Wildcard(BTreeSet::new())
    }

    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Finite(mut left), Self::Finite(right)) => {
                left.extend(right);
                Self::Finite(left)
            }
            (Self::Wildcard(mut excluded), Self::Finite(included))
            | (Self::Finite(included), Self::Wildcard(mut excluded)) => {
                excluded.retain(|subject| !included.contains(subject));
                Self::Wildcard(excluded)
            }
            (Self::Wildcard(mut left), Self::Wildcard(right)) => {
                left.retain(|subject| right.contains(subject));
                Self::Wildcard(left)
            }
        }
    }

    fn intersection(self, other: Self) -> Self {
        match (self, other) {
            (Self::Finite(mut left), Self::Finite(right)) => {
                left.retain(|subject| right.contains(subject));
                Self::Finite(left)
            }
            (Self::Finite(mut included), Self::Wildcard(excluded))
            | (Self::Wildcard(excluded), Self::Finite(mut included)) => {
                included.retain(|subject| !excluded.contains(subject));
                Self::Finite(included)
            }
            (Self::Wildcard(mut left), Self::Wildcard(right)) => {
                left.extend(right);
                Self::Wildcard(left)
            }
        }
    }

    fn exclude(self, other: Self) -> Self {
        match (self, other) {
            (Self::Finite(mut left), Self::Finite(right)) => {
                left.retain(|subject| !right.contains(subject));
                Self::Finite(left)
            }
            (Self::Finite(mut included), Self::Wildcard(excluded)) => {
                included.retain(|subject| excluded.contains(subject));
                Self::Finite(included)
            }
            (Self::Wildcard(mut excluded), Self::Finite(right)) => {
                excluded.extend(right);
                Self::Wildcard(excluded)
            }
            (Self::Wildcard(left), Self::Wildcard(mut right)) => {
                right.retain(|subject| !left.contains(subject));
                Self::Finite(right)
            }
        }
    }

    fn into_page_values(self) -> (bool, BTreeSet<EntityRef>) {
        match self {
            Self::Finite(subjects) => (false, subjects),
            Self::Wildcard(exclusions) => (true, exclusions),
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct SubjectPlanKey {
    resource: EntityRef,
    name: Name,
}

struct SubjectPlanner<'a> {
    model: &'a AuthIr,
    snapshot: &'a dyn RelationshipSnapshot,
    request: &'a ListSubjectsRequest,
    limits: EvaluationLimits,
    visiting: BTreeSet<SubjectPlanKey>,
    work: usize,
}

impl<'a> SubjectPlanner<'a> {
    fn new(
        model: &'a AuthIr,
        snapshot: &'a dyn RelationshipSnapshot,
        request: &'a ListSubjectsRequest,
        limits: EvaluationLimits,
    ) -> Self {
        Self {
            model,
            snapshot,
            request,
            limits,
            visiting: BTreeSet::new(),
            work: 0,
        }
    }

    fn enter(&self, depth: usize) -> Result<(), EvaluationError> {
        if depth > self.limits.max_depth {
            Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                "listSubjects traversal exceeds the configured depth limit",
            ))
        } else {
            Ok(())
        }
    }

    fn consume(&mut self) -> Result<(), EvaluationError> {
        if self.work >= self.limits.max_work {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                "listSubjects exceeds the configured work limit",
            ));
        }
        self.work += 1;
        Ok(())
    }

    fn named(
        &mut self,
        resource: &EntityRef,
        name: &Name,
        depth: usize,
    ) -> Result<SubjectCandidates, EvaluationError> {
        self.enter(depth)?;
        let entity_type = self.model.types().get(resource.kind()).ok_or_else(|| {
            EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!("unknown traversed type `{}`", resource.kind()),
            )
        })?;
        let key = SubjectPlanKey {
            resource: resource.clone(),
            name: name.clone(),
        };
        if !self.visiting.insert(key.clone()) {
            return Ok(SubjectCandidates::empty());
        }
        let result = if entity_type.relations().contains_key(name) {
            self.relation(resource, name, depth)
        } else if let Some(expression) = entity_type.permissions().get(name) {
            self.expression(resource, expression, depth + 1)
        } else {
            Err(EvaluationError::new(
                EvaluationErrorKind::InvalidRequest,
                format!("unknown symbol `{}.{name}`", resource.kind()),
            ))
        };
        self.visiting.remove(&key);
        result
    }

    fn expression(
        &mut self,
        resource: &EntityRef,
        expression: &IrExpression,
        depth: usize,
    ) -> Result<SubjectCandidates, EvaluationError> {
        self.enter(depth)?;
        match expression {
            IrExpression::Relation(name) | IrExpression::Permission(name) => {
                self.named(resource, name, depth)
            }
            IrExpression::Condition { name, .. } => {
                let condition = self.model.conditions().get(name).ok_or_else(|| {
                    EvaluationError::new(
                        EvaluationErrorKind::InvalidRequest,
                        format!("compiled condition `{name}` is unavailable"),
                    )
                })?;
                match self.request.context.get(condition.field()) {
                    Some(value) if value == condition.expected() => {
                        Ok(SubjectCandidates::wildcard())
                    }
                    Some(_) => Ok(SubjectCandidates::empty()),
                    None => Err(EvaluationError::new(
                        EvaluationErrorKind::InvalidRequest,
                        format!(
                            "listSubjects requires context field `{}`",
                            condition.field()
                        ),
                    )),
                }
            }
            IrExpression::TraverseRelation { relation, target }
            | IrExpression::TraversePermission { relation, target } => {
                self.traversal(resource, relation, target, depth)
            }
            IrExpression::Union(children) => {
                let mut candidates = SubjectCandidates::empty();
                for child in children {
                    candidates = candidates.union(self.expression(resource, child, depth + 1)?);
                }
                Ok(candidates)
            }
            IrExpression::Intersection(children) => {
                let mut children = children.iter();
                let Some(first) = children.next() else {
                    return Ok(SubjectCandidates::empty());
                };
                let mut candidates = self.expression(resource, first, depth + 1)?;
                for child in children {
                    candidates =
                        candidates.intersection(self.expression(resource, child, depth + 1)?);
                }
                Ok(candidates)
            }
            IrExpression::Exclusion(base, subtract) => Ok(self
                .expression(resource, base, depth + 1)?
                .exclude(self.expression(resource, subtract, depth + 1)?)),
        }
    }

    fn relation(
        &mut self,
        resource: &EntityRef,
        relation: &Name,
        depth: usize,
    ) -> Result<SubjectCandidates, EvaluationError> {
        let remaining = self.limits.max_work.saturating_sub(self.work);
        let mut tuples = self.snapshot.read_relation(
            &self.request.tenant,
            resource,
            relation,
            remaining.saturating_add(1),
        )?;
        if tuples.len() > remaining {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                "listSubjects relation fanout exceeds the configured work limit",
            ));
        }
        tuples.sort();
        let mut candidates = SubjectCandidates::empty();
        for tuple in tuples {
            self.consume()?;
            if tuple.tenant() != &self.request.tenant
                || tuple.resource() != resource
                || tuple.relation() != relation
            {
                continue;
            }
            if let Some(subject_relation) = tuple.subject().relation() {
                candidates = candidates.union(self.named(
                    &tuple.subject().without_relation(),
                    subject_relation,
                    depth + 1,
                )?);
            } else if tuple.subject().kind() == &self.request.subject_type {
                candidates = candidates.union(if tuple.subject().is_wildcard() {
                    SubjectCandidates::wildcard()
                } else {
                    SubjectCandidates::one(tuple.subject().clone())
                });
            }
        }
        Ok(candidates)
    }

    fn traversal(
        &mut self,
        resource: &EntityRef,
        relation: &Name,
        target: &Name,
        depth: usize,
    ) -> Result<SubjectCandidates, EvaluationError> {
        let remaining = self.limits.max_work.saturating_sub(self.work);
        let mut tuples = self.snapshot.read_relation(
            &self.request.tenant,
            resource,
            relation,
            remaining.saturating_add(1),
        )?;
        if tuples.len() > remaining {
            return Err(EvaluationError::new(
                EvaluationErrorKind::BudgetExceeded,
                "listSubjects traversal fanout exceeds the configured work limit",
            ));
        }
        tuples.sort();
        let mut candidates = SubjectCandidates::empty();
        for tuple in tuples {
            self.consume()?;
            if tuple.subject().relation().is_none() {
                candidates = candidates.union(self.named(tuple.subject(), target, depth + 1)?);
            }
        }
        Ok(candidates)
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

    const fn remaining_work(&self) -> usize {
        self.limits.max_work.saturating_sub(self.cost.work)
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
