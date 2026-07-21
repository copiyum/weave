use std::str::FromStr;

use napi::{Error, Result, Status};
use napi_derive::napi;
use weave_core::{
    AuthIr, CheckRequest, EntityRef, EvaluationCost, EvaluationLimits, Evaluator, ListCursor,
    ListObjectsRequest, MemoryStore, Mutation, Outcome, RelationshipTuple, RequestContext,
    Revision, TenantId, compile_model,
};
use weave_lmdb::{LmdbOptions, LmdbStore};

#[napi(object)]
pub struct EngineLimits {
    pub max_depth: Option<u32>,
    pub max_work: Option<u32>,
    pub max_witness_tuples: Option<u32>,
    pub max_page_size: Option<u32>,
}

#[napi(object)]
pub struct StorageOptions {
    pub kind: String,
    pub path: Option<String>,
    pub map_size_mb: Option<u32>,
    pub max_readers: Option<u32>,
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

    fn write(&self, model: &AuthIr, mutations: &[Mutation]) -> Result<Revision> {
        match self {
            Self::Memory(store) => store.write(model, mutations).map_err(js_error),
            Self::Lmdb(store) => store.write(model, mutations).map_err(js_error),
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
    ) -> Result<Self> {
        let model = compile_model(&model_source).map_err(js_error)?;
        let limits = match limits {
            Some(input) => limits_from_input(input)?,
            None => EvaluationLimits::default(),
        };
        Ok(Self {
            model,
            store: store_from_input(storage)?,
            limits,
        })
    }

    #[napi]
    pub fn write(&self, mutations: Vec<MutationInput>) -> Result<String> {
        let mutations = mutations
            .into_iter()
            .map(mutation_from_input)
            .collect::<Result<Vec<_>>>()?;
        self.store
            .write(&self.model, &mutations)
            .map(|revision| revision.to_string())
    }

    #[napi]
    pub fn check(&self, request: CheckInput, revision: Option<String>) -> Result<DecisionOutput> {
        let request = check_from_input(request)?;
        let evaluator = Evaluator::new(&self.model, self.store.reader(), self.limits);
        let decision = match revision {
            Some(value) => evaluator.check(&request, parse_revision(&value)?),
            None => evaluator.check_latest(&request),
        }
        .map_err(js_error)?;
        Ok(decision_output(&decision))
    }

    #[napi]
    pub fn batch_check(
        &self,
        requests: Vec<CheckInput>,
        revision: Option<String>,
    ) -> Result<Vec<DecisionOutput>> {
        let requests = requests
            .into_iter()
            .map(check_from_input)
            .collect::<Result<Vec<_>>>()?;
        let evaluator = Evaluator::new(&self.model, self.store.reader(), self.limits);
        let revision = match revision {
            Some(value) => parse_revision(&value)?,
            None => evaluator.latest_revision().map_err(js_error)?,
        };
        evaluator
            .batch_check(&requests, revision)
            .map(|decisions| decisions.iter().map(decision_output).collect())
            .map_err(js_error)
    }

    #[napi]
    pub fn list_objects(&self, input: ListObjectsInput) -> Result<ListPageOutput> {
        let tenant = TenantId::new(input.tenant).map_err(js_error)?;
        let subject = parse_entity(&input.subject)?;
        let context = context_from_input(input.context)?;
        let (cursor, revision) = match input.cursor {
            Some(cursor) => {
                let revision = parse_revision(&cursor.revision)?;
                let cursor = ListCursor::new(
                    revision,
                    cursor.last_id,
                    TenantId::new(cursor.tenant).map_err(js_error)?,
                    parse_entity(&cursor.subject)?,
                    cursor.permission,
                    cursor.object_type,
                )
                .map_err(js_error)?;
                (Some(cursor), revision)
            }
            None => {
                let evaluator = Evaluator::new(&self.model, self.store.reader(), self.limits);
                (None, evaluator.latest_revision().map_err(js_error)?)
            }
        };
        let request = ListObjectsRequest::new(
            tenant,
            subject,
            input.permission,
            input.object_type,
            usize::try_from(input.page_size).map_err(js_error)?,
            cursor,
        )
        .map_err(js_error)?
        .with_context(context);
        let evaluator = Evaluator::new(&self.model, self.store.reader(), self.limits);
        let page = evaluator
            .list_objects(&request, revision)
            .map_err(js_error)?;
        let next_cursor = page.next_cursor().map(cursor_output);
        Ok(ListPageOutput {
            objects: page.objects().iter().map(ToString::to_string).collect(),
            revision: page.revision().to_string(),
            next_cursor,
        })
    }
}

fn store_from_input(input: Option<StorageOptions>) -> Result<Store> {
    let Some(input) = input else {
        return Ok(Store::Memory(MemoryStore::new()));
    };
    match input.kind.as_str() {
        "memory" => Ok(Store::Memory(MemoryStore::new())),
        "lmdb" => {
            let path = input.path.ok_or_else(|| {
                Error::new(
                    Status::InvalidArg,
                    "LMDB storage requires a path".to_owned(),
                )
            })?;
            let mut options = LmdbOptions::new();
            if let Some(map_size_mb) = input.map_size_mb {
                if map_size_mb == 0 {
                    return Err(Error::new(
                        Status::InvalidArg,
                        "mapSizeMb must be greater than zero".to_owned(),
                    ));
                }
                let bytes = usize::try_from(map_size_mb)
                    .ok()
                    .and_then(|value| value.checked_mul(1024 * 1024))
                    .ok_or_else(|| {
                        Error::new(Status::InvalidArg, "mapSizeMb is too large".to_owned())
                    })?;
                options = options.map_size(bytes);
            }
            if let Some(max_readers) = input.max_readers {
                if max_readers == 0 {
                    return Err(Error::new(
                        Status::InvalidArg,
                        "maxReaders must be greater than zero".to_owned(),
                    ));
                }
                options = options.max_readers(max_readers);
            }
            LmdbStore::open_with_options(path, options)
                .map(Store::Lmdb)
                .map_err(js_error)
        }
        other => Err(Error::new(
            Status::InvalidArg,
            format!("unknown storage kind `{other}`; expected `memory` or `lmdb`"),
        )),
    }
}

fn limits_from_input(input: EngineLimits) -> Result<EvaluationLimits> {
    let defaults = EvaluationLimits::default();
    Ok(EvaluationLimits {
        max_depth: positive_usize(input.max_depth, defaults.max_depth, "maxDepth")?,
        max_work: positive_usize(input.max_work, defaults.max_work, "maxWork")?,
        max_witness_tuples: input
            .max_witness_tuples
            .map_or(Ok(defaults.max_witness_tuples), |value| {
                usize::try_from(value).map_err(js_error)
            })?,
        max_page_size: positive_usize(input.max_page_size, defaults.max_page_size, "maxPageSize")?,
    })
}

fn positive_usize(value: Option<u32>, default: usize, name: &str) -> Result<usize> {
    match value {
        Some(0) => Err(Error::new(
            Status::InvalidArg,
            format!("{name} must be greater than zero"),
        )),
        Some(value) => usize::try_from(value).map_err(js_error),
        None => Ok(default),
    }
}

fn mutation_from_input(input: MutationInput) -> Result<Mutation> {
    let tuple = tuple_from_input(input.tuple)?;
    match input.operation.as_str() {
        "touch" => Ok(Mutation::Touch(tuple)),
        "delete" => Ok(Mutation::Delete(tuple)),
        _ => Err(Error::new(
            Status::InvalidArg,
            "mutation operation must be `touch` or `delete`".to_owned(),
        )),
    }
}

fn tuple_from_input(input: TupleInput) -> Result<RelationshipTuple> {
    RelationshipTuple::new(
        TenantId::new(input.tenant).map_err(js_error)?,
        parse_entity(&input.resource)?,
        input.relation,
        parse_entity(&input.subject)?,
    )
    .map_err(js_error)
}

fn check_from_input(input: CheckInput) -> Result<CheckRequest> {
    let request = CheckRequest::new(
        TenantId::new(input.tenant).map_err(js_error)?,
        parse_entity(&input.subject)?,
        input.permission,
        parse_entity(&input.resource)?,
    )
    .map_err(js_error)?;
    Ok(request.with_context(context_from_input(input.context)?))
}

fn context_from_input(input: Option<Vec<ContextInput>>) -> Result<RequestContext> {
    let mut context = RequestContext::new();
    for entry in input.unwrap_or_default() {
        context.insert(entry.name, entry.value).map_err(js_error)?;
    }
    Ok(context)
}

fn parse_entity(value: &str) -> Result<EntityRef> {
    let (kind, remainder) = value.split_once(':').ok_or_else(|| {
        Error::new(
            Status::InvalidArg,
            "entity reference must contain `:`".to_owned(),
        )
    })?;
    match remainder.split_once('#') {
        Some((id, relation)) => EntityRef::subject_set(kind, id, relation).map_err(js_error),
        None => EntityRef::new(kind, remainder).map_err(js_error),
    }
}

fn parse_revision(value: &str) -> Result<Revision> {
    Revision::from_str(value).map_err(js_error)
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

fn js_error(error: impl std::fmt::Display) -> Error {
    Error::new(Status::GenericFailure, error.to_string())
}
