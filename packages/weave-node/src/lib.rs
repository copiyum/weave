use std::str::FromStr;

use napi::Error;
use napi_derive::napi;
use weave_core::{
    AuthIr, AuthorizationRevision, CheckRequest, EntityRef, EvaluationCost, EvaluationError,
    EvaluationErrorKind, EvaluationLimits, Evaluator, InputError, ListCursor, ListObjectsRequest,
    MemoryError, MemoryStore, ModelError, Mutation, Outcome, RelationshipFilter, RelationshipTuple,
    RequestContext, TenantId, compile_model,
};
use weave_lmdb::{LmdbError, LmdbOptions, LmdbStore};

type JsResult<T> = napi::Result<T, &'static str>;
type JsError = Error<&'static str>;

#[napi(object)]
pub struct EngineLimits {
    pub max_depth: Option<u32>,
    pub max_work: Option<u32>,
    pub max_witness_tuples: Option<u32>,
    pub max_page_size: Option<u32>,
    pub max_write_batch: Option<u32>,
}

#[napi(object)]
pub struct StorageOptions {
    pub kind: String,
    pub path: Option<String>,
    pub map_size_mb: Option<u32>,
    pub max_readers: Option<u32>,
    pub max_history_revisions: Option<u32>,
    pub restore_from: Option<String>,
}

#[napi(object)]
pub struct TupleInput {
    pub tenant: String,
    pub resource: String,
    pub relation: String,
    pub subject: String,
}

#[napi(object)]
pub struct MutationInput {
    pub operation: String,
    pub tuple: TupleInput,
}

#[napi(object)]
pub struct ContextInput {
    pub name: String,
    pub value: bool,
}

#[napi(object)]
pub struct CheckInput {
    pub tenant: String,
    pub subject: String,
    pub permission: String,
    pub resource: String,
    pub context: Option<Vec<ContextInput>>,
}

#[napi(object)]
pub struct EvaluationCostOutput {
    pub work: u32,
    pub tuples_read: u32,
    pub max_depth: u32,
}

#[napi(object)]
pub struct DecisionOutput {
    pub outcome: String,
    pub allowed: bool,
    pub revision: String,
    pub witness: Vec<String>,
    pub witness_truncated: bool,
    pub cost: EvaluationCostOutput,
}

#[napi(object)]
pub struct CursorInput {
    pub revision: String,
    pub last_id: String,
    pub tenant: String,
    pub subject: String,
    pub permission: String,
    pub object_type: String,
}

#[napi(object)]
pub struct ListObjectsInput {
    pub tenant: String,
    pub subject: String,
    pub permission: String,
    pub object_type: String,
    pub page_size: u32,
    pub cursor: Option<CursorInput>,
    pub context: Option<Vec<ContextInput>>,
}

#[napi(object)]
pub struct CursorOutput {
    pub revision: String,
    pub last_id: String,
    pub tenant: String,
    pub subject: String,
    pub permission: String,
    pub object_type: String,
}

#[napi(object)]
pub struct ListPageOutput {
    pub objects: Vec<String>,
    pub revision: String,
    pub next_cursor: Option<CursorOutput>,
}

#[napi(object)]
pub struct RelationshipFilterInput {
    pub tenant: String,
    pub resource: Option<String>,
    pub relation: Option<String>,
    pub subject: Option<String>,
}

#[napi(object)]
pub struct RelationshipPageOutput {
    pub relationships: Vec<TupleInput>,
    pub revision: String,
    pub next_cursor: Option<TupleInput>,
}

#[napi(object)]
pub struct StorageStatsOutput {
    pub latest_revision: String,
    pub oldest_relationship_revision: String,
    pub retained_revisions: f64,
    pub live_tuples: f64,
    pub map_size_bytes: f64,
    pub used_bytes: f64,
    pub file_bytes: f64,
}

#[napi(js_name = "WeaveEngine")]
pub struct JsWeaveEngine {
    model: AuthIr,
    store: Store,
    limits: EvaluationLimits,
}

enum Store {
    Memory(MemoryStore),
    Lmdb(LmdbStore),
}

impl Store {
    fn reader(&self) -> &dyn weave_core::RelationshipReader {
        match self {
            Self::Memory(store) => store,
            Self::Lmdb(store) => store,
        }
    }

    fn write(
        &self,
        model: &AuthIr,
        expected: Option<AuthorizationRevision>,
        mutations: &[Mutation],
    ) -> JsResult<AuthorizationRevision> {
        match self {
            Self::Memory(store) => store
                .write_if(model, expected, mutations)
                .map_err(memory_error),
            Self::Lmdb(store) => store
                .write_if(model, expected, mutations)
                .map_err(lmdb_error),
        }
    }
}

#[napi]
impl JsWeaveEngine {
    #[napi(constructor)]
    pub fn new(
        model_source: String,
        limits: Option<EngineLimits>,
        storage: Option<StorageOptions>,
    ) -> napi::Result<Self, &'static str> {
        let model = compile_model(&model_source).map_err(model_error)?;
        let limits = match limits {
            Some(input) => limits_from_input(input)?,
            None => EvaluationLimits::default(),
        };
        let store = store_from_input(storage, &model)?;
        Ok(Self {
            model,
            store,
            limits,
        })
    }

    #[napi]
    pub fn write(
        &self,
        mutations: Vec<MutationInput>,
        expected_revision: Option<String>,
    ) -> napi::Result<String, &'static str> {
        if mutations.len() > self.limits.max_write_batch {
            return Err(invalid_arg(format!(
                "mutation batch exceeds limit {}",
                self.limits.max_write_batch
            )));
        }
        let mutations = mutations
            .into_iter()
            .map(mutation_from_input)
            .collect::<JsResult<Vec<_>>>()?;
        self.store
            .write(
                &self.model,
                expected_revision
                    .as_deref()
                    .map(parse_revision)
                    .transpose()?,
                &mutations,
            )
            .map(|revision| revision.to_string())
    }

    #[napi]
    pub fn check(
        &self,
        request: CheckInput,
        revision: Option<String>,
    ) -> napi::Result<DecisionOutput, &'static str> {
        let request = check_from_input(request)?;
        let evaluator = Evaluator::new(&self.model, self.store.reader(), self.limits);
        let decision = match revision {
            Some(value) => evaluator.check(&request, parse_revision(&value)?),
            None => evaluator.check_latest(&request),
        }
        .map_err(evaluation_error)?;
        Ok(decision_output(&decision))
    }

    #[napi]
    pub fn batch_check(
        &self,
        requests: Vec<CheckInput>,
        revision: Option<String>,
    ) -> napi::Result<Vec<DecisionOutput>, &'static str> {
        let requests = requests
            .into_iter()
            .map(check_from_input)
            .collect::<JsResult<Vec<_>>>()?;
        let evaluator = Evaluator::new(&self.model, self.store.reader(), self.limits);
        let revision = match revision {
            Some(value) => parse_revision(&value)?,
            None => evaluator.latest_revision().map_err(evaluation_error)?,
        };
        evaluator
            .batch_check(&requests, revision)
            .map(|decisions| decisions.iter().map(decision_output).collect())
            .map_err(evaluation_error)
    }

    #[napi]
    pub fn list_objects(
        &self,
        input: ListObjectsInput,
    ) -> napi::Result<ListPageOutput, &'static str> {
        let tenant = TenantId::new(input.tenant).map_err(input_error)?;
        let subject = parse_entity(&input.subject)?;
        let context = context_from_input(input.context)?;
        let (cursor, revision) = match input.cursor {
            Some(cursor) => {
                let revision = parse_revision(&cursor.revision)?;
                let cursor = ListCursor::new(
                    revision,
                    cursor.last_id,
                    TenantId::new(cursor.tenant).map_err(input_error)?,
                    parse_entity(&cursor.subject)?,
                    cursor.permission,
                    cursor.object_type,
                )
                .map_err(input_error)?;
                (Some(cursor), revision)
            }
            None => {
                let evaluator = Evaluator::new(&self.model, self.store.reader(), self.limits);
                (None, evaluator.latest_revision().map_err(evaluation_error)?)
            }
        };
        let request = ListObjectsRequest::new(
            tenant,
            subject,
            input.permission,
            input.object_type,
            usize::try_from(input.page_size).map_err(internal_error)?,
            cursor,
        )
        .map_err(input_error)?
        .with_context(context);
        let evaluator = Evaluator::new(&self.model, self.store.reader(), self.limits);
        let page = evaluator
            .list_objects(&request, revision)
            .map_err(evaluation_error)?;
        let next_cursor = page.next_cursor().map(cursor_output);
        Ok(ListPageOutput {
            objects: page.objects().iter().map(ToString::to_string).collect(),
            revision: page.revision().to_string(),
            next_cursor,
        })
    }

    #[napi]
    pub fn read_relationships(
        &self,
        input: RelationshipFilterInput,
        revision: Option<String>,
        page_size: u32,
        after: Option<TupleInput>,
    ) -> napi::Result<RelationshipPageOutput, &'static str> {
        let page_size = usize::try_from(page_size).map_err(internal_error)?;
        if page_size == 0 || page_size > self.limits.max_page_size {
            return Err(invalid_arg(format!(
                "pageSize must be between 1 and {}",
                self.limits.max_page_size
            )));
        }
        let filter = relationship_filter_from_input(input)?;
        let revision = revision
            .as_deref()
            .map(parse_revision)
            .transpose()?
            .map_or_else(
                || {
                    self.store
                        .reader()
                        .latest_revision()
                        .map_err(evaluation_error)
                },
                Ok,
            )?;
        let after = after.map(tuple_from_input).transpose()?;
        let snapshot = self
            .store
            .reader()
            .snapshot(revision)
            .map_err(evaluation_error)?;
        let mut tuples = snapshot
            .read_relationships(&filter, after.as_ref(), page_size.saturating_add(1))
            .map_err(evaluation_error)?;
        let has_more = tuples.len() > page_size;
        tuples.truncate(page_size);
        let next_cursor = has_more.then(|| tuples.last().map(tuple_output)).flatten();
        Ok(RelationshipPageOutput {
            relationships: tuples.iter().map(tuple_output).collect(),
            revision: revision.to_string(),
            next_cursor,
        })
    }

    #[napi]
    pub fn delete_relationships(
        &self,
        input: RelationshipFilterInput,
        expected_revision: Option<String>,
    ) -> napi::Result<String, &'static str> {
        let filter = relationship_filter_from_input(input)?;
        let expected = expected_revision
            .as_deref()
            .map(parse_revision)
            .transpose()?
            .map_or_else(
                || {
                    self.store
                        .reader()
                        .latest_revision()
                        .map_err(evaluation_error)
                },
                Ok,
            )?;
        let snapshot = self
            .store
            .reader()
            .snapshot(expected)
            .map_err(evaluation_error)?;
        let tuples = snapshot
            .read_relationships(&filter, None, self.limits.max_write_batch.saturating_add(1))
            .map_err(evaluation_error)?;
        if tuples.len() > self.limits.max_write_batch {
            return Err(invalid_arg(format!(
                "filtered delete exceeds limit {}; narrow the filter",
                self.limits.max_write_batch
            )));
        }
        drop(snapshot);
        let mutations = tuples.into_iter().map(Mutation::Delete).collect::<Vec<_>>();
        self.store
            .write(&self.model, Some(expected), &mutations)
            .map(|revision| revision.to_string())
    }

    #[napi]
    pub fn backup(&self, path: String) -> napi::Result<(), &'static str> {
        match &self.store {
            Store::Lmdb(store) => store.backup(path).map_err(lmdb_error),
            Store::Memory(_) => Err(invalid_arg("memory storage cannot be backed up")),
        }
    }

    #[napi]
    pub fn prune_history(&self) -> napi::Result<String, &'static str> {
        match &self.store {
            Store::Lmdb(store) => store
                .prune_history()
                .map(|revision| revision.to_string())
                .map_err(lmdb_error),
            Store::Memory(_) => Err(invalid_arg("memory storage has no disk history")),
        }
    }

    #[napi]
    pub fn storage_stats(&self) -> napi::Result<StorageStatsOutput, &'static str> {
        let stats = match &self.store {
            Store::Lmdb(store) => store.stats().map_err(lmdb_error)?,
            Store::Memory(_) => return Err(invalid_arg("memory storage has no disk statistics")),
        };
        Ok(StorageStatsOutput {
            latest_revision: stats.latest_revision.to_string(),
            oldest_relationship_revision: stats.oldest_relationship_revision.to_string(),
            retained_revisions: stats.retained_revisions as f64,
            live_tuples: stats.live_tuples as f64,
            map_size_bytes: stats.map_size as f64,
            used_bytes: stats.used_bytes as f64,
            file_bytes: stats.file_bytes as f64,
        })
    }
}

fn store_from_input(input: Option<StorageOptions>, model: &AuthIr) -> JsResult<Store> {
    let Some(input) = input else {
        return Ok(Store::Memory(MemoryStore::new(model)));
    };
    match input.kind.as_str() {
        "memory" => Ok(Store::Memory(MemoryStore::new(model))),
        "lmdb" => {
            let path = input
                .path
                .ok_or_else(|| invalid_arg("LMDB storage requires a path"))?;
            let mut options = LmdbOptions::new();
            if let Some(map_size_mb) = input.map_size_mb {
                if map_size_mb == 0 {
                    return Err(invalid_arg("mapSizeMb must be greater than zero"));
                }
                let bytes = usize::try_from(map_size_mb)
                    .ok()
                    .and_then(|value| value.checked_mul(1024 * 1024))
                    .ok_or_else(|| invalid_arg("mapSizeMb is too large"))?;
                options = options.map_size(bytes);
            }
            if let Some(max_readers) = input.max_readers {
                if max_readers == 0 {
                    return Err(invalid_arg("maxReaders must be greater than zero"));
                }
                options = options.max_readers(max_readers);
            }
            if let Some(max_history_revisions) = input.max_history_revisions {
                if max_history_revisions == 0 {
                    return Err(invalid_arg("maxHistoryRevisions must be greater than zero"));
                }
                options = options.max_history_revisions(u64::from(max_history_revisions));
            }
            let store = match input.restore_from {
                Some(backup) => LmdbStore::restore(backup, path, model, options),
                None => LmdbStore::open_with_options(path, model, options),
            };
            store.map(Store::Lmdb).map_err(lmdb_error)
        }
        other => Err(invalid_arg(format!(
            "unknown storage kind `{other}`; expected `memory` or `lmdb`"
        ))),
    }
}

fn limits_from_input(input: EngineLimits) -> JsResult<EvaluationLimits> {
    let defaults = EvaluationLimits::default();
    Ok(EvaluationLimits {
        max_depth: positive_usize(input.max_depth, defaults.max_depth, "maxDepth")?,
        max_work: positive_usize(input.max_work, defaults.max_work, "maxWork")?,
        max_witness_tuples: input
            .max_witness_tuples
            .map_or(Ok(defaults.max_witness_tuples), |value| {
                usize::try_from(value).map_err(internal_error)
            })?,
        max_page_size: positive_usize(input.max_page_size, defaults.max_page_size, "maxPageSize")?,
        max_write_batch: positive_usize(
            input.max_write_batch,
            defaults.max_write_batch,
            "maxWriteBatch",
        )?,
    })
}

fn positive_usize(value: Option<u32>, default: usize, name: &str) -> JsResult<usize> {
    match value {
        Some(0) => Err(invalid_arg(format!("{name} must be greater than zero"))),
        Some(value) => usize::try_from(value).map_err(internal_error),
        None => Ok(default),
    }
}

fn mutation_from_input(input: MutationInput) -> JsResult<Mutation> {
    let tuple = tuple_from_input(input.tuple)?;
    match input.operation.as_str() {
        "touch" => Ok(Mutation::Touch(tuple)),
        "delete" => Ok(Mutation::Delete(tuple)),
        _ => Err(invalid_arg(
            "mutation operation must be `touch` or `delete`",
        )),
    }
}

fn tuple_from_input(input: TupleInput) -> JsResult<RelationshipTuple> {
    RelationshipTuple::new(
        TenantId::new(input.tenant).map_err(input_error)?,
        parse_entity(&input.resource)?,
        input.relation,
        parse_entity(&input.subject)?,
    )
    .map_err(input_error)
}

fn tuple_output(tuple: &RelationshipTuple) -> TupleInput {
    TupleInput {
        tenant: tuple.tenant().to_string(),
        resource: tuple.resource().to_string(),
        relation: tuple.relation().to_string(),
        subject: tuple.subject().to_string(),
    }
}

fn relationship_filter_from_input(input: RelationshipFilterInput) -> JsResult<RelationshipFilter> {
    let mut filter = RelationshipFilter::new(TenantId::new(input.tenant).map_err(input_error)?);
    if let Some(resource) = input.resource {
        let resource = parse_entity(&resource)?;
        if resource.relation().is_some() {
            return Err(invalid_arg("relationship filter resource must be concrete"));
        }
        filter = filter.with_resource(resource);
    }
    if let Some(relation) = input.relation {
        filter = filter.with_relation(relation).map_err(input_error)?;
    }
    if let Some(subject) = input.subject {
        filter = filter.with_subject(parse_entity(&subject)?);
    }
    Ok(filter)
}

fn check_from_input(input: CheckInput) -> JsResult<CheckRequest> {
    let request = CheckRequest::new(
        TenantId::new(input.tenant).map_err(input_error)?,
        parse_entity(&input.subject)?,
        input.permission,
        parse_entity(&input.resource)?,
    )
    .map_err(input_error)?;
    Ok(request.with_context(context_from_input(input.context)?))
}

fn context_from_input(input: Option<Vec<ContextInput>>) -> JsResult<RequestContext> {
    let mut context = RequestContext::new();
    for entry in input.unwrap_or_default() {
        context
            .insert(entry.name, entry.value)
            .map_err(input_error)?;
    }
    Ok(context)
}

fn parse_entity(value: &str) -> JsResult<EntityRef> {
    let (kind, remainder) = value
        .split_once(':')
        .ok_or_else(|| invalid_arg("entity reference must contain `:`"))?;
    match remainder.split_once('#') {
        Some((id, relation)) => EntityRef::subject_set(kind, id, relation).map_err(input_error),
        None => EntityRef::new(kind, remainder).map_err(input_error),
    }
}

fn parse_revision(value: &str) -> JsResult<AuthorizationRevision> {
    AuthorizationRevision::from_str(value).map_err(input_error)
}

fn decision_output(decision: &weave_core::Decision) -> DecisionOutput {
    DecisionOutput {
        outcome: match decision.outcome() {
            Outcome::Allow => "allow",
            Outcome::Deny => "deny",
            Outcome::Indeterminate => "indeterminate",
        }
        .to_owned(),
        allowed: decision.allowed(),
        revision: decision.revision().to_string(),
        witness: decision.witness().iter().map(ToString::to_string).collect(),
        witness_truncated: decision.witness_truncated(),
        cost: cost_output(decision.cost()),
    }
}

fn cost_output(cost: EvaluationCost) -> EvaluationCostOutput {
    EvaluationCostOutput {
        work: u32::try_from(cost.work).unwrap_or(u32::MAX),
        tuples_read: u32::try_from(cost.tuples_read).unwrap_or(u32::MAX),
        max_depth: u32::try_from(cost.max_depth).unwrap_or(u32::MAX),
    }
}

fn cursor_output(cursor: &ListCursor) -> CursorOutput {
    CursorOutput {
        revision: cursor.revision().to_string(),
        last_id: cursor.last_id().to_owned(),
        tenant: cursor.tenant().to_string(),
        subject: cursor.subject().to_string(),
        permission: cursor.permission().to_string(),
        object_type: cursor.object_type().to_string(),
    }
}

fn model_error(error: ModelError) -> JsError {
    Error::new("WEAVE_MODEL_INVALID", error.to_string())
}

fn input_error(error: InputError) -> JsError {
    Error::new("WEAVE_INVALID_ARGUMENT", error.to_string())
}

fn evaluation_error(error: EvaluationError) -> JsError {
    let code = match error.kind() {
        EvaluationErrorKind::InvalidRequest => "WEAVE_INVALID_ARGUMENT",
        EvaluationErrorKind::BudgetExceeded => "WEAVE_BUDGET_EXCEEDED",
        EvaluationErrorKind::RevisionUnavailable => "WEAVE_REVISION_UNAVAILABLE",
        EvaluationErrorKind::ModelMismatch => "WEAVE_MODEL_MISMATCH",
        EvaluationErrorKind::UnindexedList => "WEAVE_UNINDEXED_LIST",
        EvaluationErrorKind::StoreUnavailable => "WEAVE_STORE_UNAVAILABLE",
    };
    Error::new(code, error.to_string())
}

fn memory_error(error: MemoryError) -> JsError {
    let code = match &error {
        MemoryError::InvalidTuple(_) => "WEAVE_INVALID_ARGUMENT",
        MemoryError::RevisionExhausted => "WEAVE_REVISION_EXHAUSTED",
        MemoryError::LockPoisoned => "WEAVE_STORE_UNAVAILABLE",
        MemoryError::ModelMismatch => "WEAVE_MODEL_MISMATCH",
        MemoryError::RevisionConflict { .. } => "WEAVE_REVISION_CONFLICT",
        MemoryError::BatchTooLarge => "WEAVE_INVALID_ARGUMENT",
    };
    Error::new(code, error.to_string())
}

fn lmdb_error(error: LmdbError) -> JsError {
    let code = if error.is_capacity_exhausted() {
        "WEAVE_STORAGE_CAPACITY"
    } else {
        match &error {
            LmdbError::InvalidTuple(_) | LmdbError::InvalidOption(_) => "WEAVE_INVALID_ARGUMENT",
            LmdbError::Database(_) | LmdbError::Io(_) => "WEAVE_STORE_UNAVAILABLE",
            LmdbError::IncompatibleSchema(_) => "WEAVE_INCOMPATIBLE_STORE",
            LmdbError::CorruptData(_) => "WEAVE_CORRUPT_STORE",
            LmdbError::RevisionExhausted => "WEAVE_REVISION_EXHAUSTED",
            LmdbError::ModelMismatch => "WEAVE_MODEL_MISMATCH",
            LmdbError::RevisionConflict { .. } => "WEAVE_REVISION_CONFLICT",
            LmdbError::BatchTooLarge => "WEAVE_INVALID_ARGUMENT",
            LmdbError::RestoreTargetNotEmpty => "WEAVE_RESTORE_TARGET_NOT_EMPTY",
        }
    };
    Error::new(code, error.to_string())
}

fn internal_error(error: impl std::fmt::Display) -> JsError {
    Error::new("WEAVE_INTERNAL", error.to_string())
}

fn invalid_arg(message: impl Into<String>) -> JsError {
    Error::new("WEAVE_INVALID_ARGUMENT", message.into())
}
