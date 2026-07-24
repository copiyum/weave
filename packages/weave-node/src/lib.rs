use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::{Arc, RwLock};

use napi::bindgen_prelude::spawn_blocking;
use napi::{Error, Status};
use napi_derive::napi;
use weave_core::{
    AuthIr, AuthorizationRevision, CheckRequest, EntityRef, EvaluationCost, EvaluationError,
    EvaluationErrorKind, EvaluationLimits, Evaluator, InputError, ListCursor, ListObjectsRequest,
    ListSubjectsCursor, ListSubjectsRequest, MemoryError, MemoryStore, ModelError, Mutation,
    Outcome, RelationshipFilter, RelationshipTuple, RequestContext, Revision, TenantId,
    compile_model, parse_model_assertions,
};
use weave_lmdb::{LmdbError, LmdbErrorKind, LmdbOptions, LmdbStore};

type JsResult<T> = napi::Result<T, &'static str>;
type JsError = Error<&'static str>;

#[napi(object)]
pub struct EngineLimits {
    pub max_depth: Option<u32>,
    pub max_work: Option<u32>,
    pub max_witness_tuples: Option<u32>,
    pub max_page_size: Option<u32>,
    pub max_write_batch: Option<u32>,
    pub max_contextual_tuples: Option<u32>,
}

#[napi(object)]
pub struct StorageOptions {
    #[napi(ts_type = "'memory' | 'lmdb'")]
    pub kind: String,
    pub path: Option<String>,
    pub map_size_mb: Option<u32>,
    pub max_readers: Option<u32>,
    pub max_history_revisions: Option<u32>,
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
    #[napi(ts_type = "'touch' | 'delete'")]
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
    pub contextual_tuples: Option<Vec<TupleInput>>,
    pub correlation_id: Option<String>,
}

#[napi(object)]
pub struct EvaluationCostOutput {
    pub work: u32,
    pub tuples_read: u32,
    pub max_depth: u32,
}

#[napi(object)]
pub struct DecisionOutput {
    #[napi(ts_type = "'allow' | 'deny' | 'indeterminate'")]
    pub outcome: String,
    pub allowed: bool,
    pub revision: String,
    pub witness: Vec<String>,
    pub witness_truncated: bool,
    pub cost: EvaluationCostOutput,
}

#[napi(object)]
pub struct BatchErrorOutput {
    #[napi(
        ts_type = "'WEAVE_INVALID_ARGUMENT' | 'WEAVE_MODEL_MISMATCH' | 'WEAVE_REVISION_UNAVAILABLE' | 'WEAVE_BUDGET_EXCEEDED' | 'WEAVE_UNINDEXED_LIST' | 'WEAVE_STORE_UNAVAILABLE'"
    )]
    pub code: String,
    pub message: String,
}

#[napi(object)]
pub struct BatchResultOutput {
    pub correlation_id: Option<String>,
    pub decision: Option<DecisionOutput>,
    pub error: Option<BatchErrorOutput>,
}

#[napi(object)]
pub struct ListObjectsInput {
    pub tenant: String,
    pub subject: String,
    pub permission: String,
    pub object_type: String,
    pub page_size: u32,
    pub cursor: Option<String>,
    pub context: Option<Vec<ContextInput>>,
    pub contextual_tuples: Option<Vec<TupleInput>>,
}

#[napi(object)]
pub struct ListPageOutput {
    pub objects: Vec<String>,
    pub revision: String,
    pub next_cursor: Option<String>,
}

#[napi(object)]
pub struct ListSubjectsInput {
    pub tenant: String,
    pub resource: String,
    pub permission: String,
    pub subject_type: String,
    pub page_size: u32,
    pub cursor: Option<String>,
    pub context: Option<Vec<ContextInput>>,
    pub contextual_tuples: Option<Vec<TupleInput>>,
}

#[napi(object)]
pub struct ListSubjectsPageOutput {
    pub wildcard: bool,
    pub subjects: Vec<String>,
    pub revision: String,
    pub next_cursor: Option<String>,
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
    pub next_cursor: Option<String>,
}

#[napi(object)]
pub struct StorageStatsOutput {
    pub schema_version: f64,
    pub latest_revision: String,
    pub oldest_relationship_revision: String,
    pub retained_revisions: f64,
    pub live_tuples: f64,
    pub max_history_revisions: f64,
    pub max_readers: u32,
    pub readers: u32,
    pub expiration_records: f64,
    pub map_size_bytes: f64,
    pub used_bytes: f64,
    pub file_bytes: f64,
}

#[napi(object)]
pub struct ModelInfoOutput {
    pub id: String,
    pub language_version: u32,
    pub source: String,
}

#[napi(object)]
pub struct ActivationReportOutput {
    pub checked_shapes: f64,
    pub checked_tuples: f64,
    pub incompatible_tuples: f64,
    pub samples: Vec<String>,
}

#[napi(object)]
pub struct ModelVersionOutput {
    pub id: String,
    pub activated_at: String,
    pub source: String,
}

#[napi(object)]
pub struct StoreInspectionOutput {
    pub schema_version: f64,
    pub current_schema_version: f64,
    pub latest_revision: Option<String>,
    pub active_model: Option<String>,
}

#[napi(object)]
pub struct MigrationPlanOutput {
    pub from: f64,
    pub to: f64,
    pub required: bool,
}

#[napi(object)]
pub struct IntegrityReportOutput {
    pub healthy: bool,
    pub full: bool,
    pub checked_records: f64,
    pub findings: Vec<String>,
    pub truncated: bool,
}

#[napi(object)]
pub struct AssertionFailureOutput {
    pub line: u32,
    #[napi(ts_type = "'allow' | 'deny' | 'indeterminate'")]
    pub expected: String,
    #[napi(ts_type = "'allow' | 'deny' | 'indeterminate'")]
    pub actual: String,
}

#[napi(object)]
pub struct AssertionReportOutput {
    pub compatible: bool,
    pub checked: u32,
    pub failures: Vec<AssertionFailureOutput>,
}

#[napi(object)]
pub struct LogicalExportOutput {
    pub format_version: u32,
    pub revision: String,
    pub tuples: f64,
    pub digest: String,
}

#[napi(object)]
pub struct LogicalImportOutput {
    pub source_revision: String,
    pub imported_revision: String,
    pub tuples: f64,
    pub model_source: String,
}

#[napi(object)]
pub struct RestoreOutput {
    pub revision: String,
    pub model_source: String,
}

#[napi(js_name = "validateModel")]
pub fn validate_model(model_source: String) -> napi::Result<ModelInfoOutput, &'static str> {
    compile_model(&model_source)
        .map(|model| model_info_output(&model))
        .map_err(model_error)
}

#[napi(js_name = "inspectStore")]
pub async fn inspect_store(path: String) -> napi::Result<StoreInspectionOutput> {
    spawn_blocking(move || {
        let inspection = LmdbStore::inspect(path, LmdbOptions::new()).map_err(lmdb_error)?;
        Ok(StoreInspectionOutput {
            schema_version: inspection.schema_version as f64,
            current_schema_version: inspection.current_schema_version as f64,
            latest_revision: inspection
                .latest_revision
                .map(|revision| revision.to_string()),
            active_model: inspection.active_model.map(|model| model.to_string()),
        })
    })
    .await
    .map_err(|error| async_error(join_error(error)))?
    .map_err(async_error)
}

#[napi(js_name = "planMigration")]
pub async fn plan_migration(path: String) -> napi::Result<MigrationPlanOutput> {
    spawn_blocking(move || {
        let plan = LmdbStore::plan_migration(path, LmdbOptions::new()).map_err(lmdb_error)?;
        Ok(MigrationPlanOutput {
            from: plan.from as f64,
            to: plan.to as f64,
            required: plan.required,
        })
    })
    .await
    .map_err(|error| async_error(join_error(error)))?
    .map_err(async_error)
}

#[napi(js_name = "migrateStore")]
pub async fn migrate_store(
    path: String,
    model_source: String,
) -> napi::Result<StoreInspectionOutput> {
    spawn_blocking(move || {
        let model = compile_model(&model_source).map_err(model_error)?;
        let store = LmdbStore::migrate(&path, &model, LmdbOptions::new()).map_err(lmdb_error)?;
        let stats = store.stats().map_err(lmdb_error)?;
        Ok(StoreInspectionOutput {
            schema_version: stats.schema_version as f64,
            current_schema_version: stats.schema_version as f64,
            latest_revision: Some(stats.latest_revision.relationships().to_string()),
            active_model: Some(stats.latest_revision.model().to_string()),
        })
    })
    .await
    .map_err(|error| async_error(join_error(error)))?
    .map_err(async_error)
}

#[napi(js_name = "importLogical")]
pub async fn import_logical(source: String, target: String) -> napi::Result<LogicalImportOutput> {
    spawn_blocking(move || {
        let (store, manifest) =
            LmdbStore::import_logical(source, target, LmdbOptions::new()).map_err(lmdb_error)?;
        let imported = store.stats().map_err(lmdb_error)?.latest_revision;
        let model = store.model(imported.model()).map_err(lmdb_error)?;
        Ok(LogicalImportOutput {
            source_revision: manifest.revision.to_string(),
            imported_revision: imported.to_string(),
            tuples: manifest.tuples as f64,
            model_source: model.canonical_text(),
        })
    })
    .await
    .map_err(|error| async_error(join_error(error)))?
    .map_err(async_error)
}

#[napi(js_name = "restoreBackup")]
pub async fn restore_backup(backup: String, target: String) -> napi::Result<RestoreOutput> {
    spawn_blocking(move || {
        let store = LmdbStore::restore(backup, target, LmdbOptions::new()).map_err(lmdb_error)?;
        let revision = store.stats().map_err(lmdb_error)?.latest_revision;
        let model = store.model(revision.model()).map_err(lmdb_error)?;
        Ok(RestoreOutput {
            revision: revision.to_string(),
            model_source: model.canonical_text(),
        })
    })
    .await
    .map_err(|error| async_error(join_error(error)))?
    .map_err(async_error)
}

#[napi(js_name = "WeaveEngine")]
pub struct JsWeaveEngine {
    state: Option<Arc<EngineState>>,
}

struct EngineState {
    models: RwLock<BTreeMap<weave_core::ModelId, AuthIr>>,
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

    fn activate_model(
        &self,
        model: &AuthIr,
        expected: AuthorizationRevision,
    ) -> JsResult<AuthorizationRevision> {
        match self {
            Self::Memory(store) => store.activate_model(model, expected).map_err(memory_error),
            Self::Lmdb(store) => store.activate_model(model, expected).map_err(lmdb_error),
        }
    }

    fn activation_dry_run(&self, model: &AuthIr) -> JsResult<weave_core::ModelCompatibilityReport> {
        match self {
            Self::Memory(store) => store.activation_dry_run(model).map_err(memory_error),
            Self::Lmdb(store) => store.activation_dry_run(model).map_err(lmdb_error),
        }
    }
}

impl EngineState {
    fn model_for_revision(&self, revision: AuthorizationRevision) -> JsResult<AuthIr> {
        if let Some(model) = self
            .models
            .read()
            .map_err(|_| internal_error("model registry lock is poisoned"))?
            .get(&revision.model())
            .cloned()
        {
            return Ok(model);
        }
        let Store::Lmdb(store) = &self.store else {
            return Err(Error::new(
                "WEAVE_MODEL_MISMATCH",
                "model source is unavailable for the requested revision",
            ));
        };
        let model = store.model_at_revision(revision).map_err(lmdb_error)?;
        self.models
            .write()
            .map_err(|_| internal_error("model registry lock is poisoned"))?
            .insert(model.id(), model.clone());
        Ok(model)
    }

    fn latest_model(&self) -> JsResult<(AuthIr, AuthorizationRevision)> {
        let revision = self
            .store
            .reader()
            .latest_revision()
            .map_err(evaluation_error)?;
        Ok((self.model_for_revision(revision)?, revision))
    }
}

impl JsWeaveEngine {
    fn state(&self) -> JsResult<&Arc<EngineState>> {
        self.state
            .as_ref()
            .ok_or_else(|| Error::new("WEAVE_CLOSED", "engine is closed"))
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
        let mut models = BTreeMap::new();
        models.insert(model.id(), model);
        Ok(Self {
            state: Some(Arc::new(EngineState {
                models: RwLock::new(models),
                store,
                limits,
            })),
        })
    }

    /// Releases this engine handle. Already queued work is allowed to finish.
    #[napi]
    pub fn close(&mut self) -> bool {
        self.state.take().is_some()
    }

    #[napi]
    pub fn model_info(
        &self,
        revision: Option<String>,
    ) -> napi::Result<ModelInfoOutput, &'static str> {
        let state = self.state()?;
        let model = match revision {
            Some(revision) => state.model_for_revision(parse_revision(&revision)?)?,
            None => state.latest_model()?.0,
        };
        Ok(model_info_output(&model))
    }

    #[napi]
    pub async fn activation_dry_run(
        &self,
        model_source: String,
    ) -> napi::Result<ActivationReportOutput> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let model = compile_model(&model_source).map_err(model_error)?;
            state
                .store
                .activation_dry_run(&model)
                .map(activation_report_output)
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn activate_model(
        &self,
        model_source: String,
        expected_revision: String,
    ) -> napi::Result<String> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let model = compile_model(&model_source).map_err(model_error)?;
            let revision = state
                .store
                .activate_model(&model, parse_revision(&expected_revision)?)?;
            state
                .models
                .write()
                .map_err(|_| internal_error("model registry lock is poisoned"))?
                .insert(model.id(), model);
            Ok(revision.to_string())
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn model_history(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> napi::Result<Vec<ModelVersionOutput>> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let after = after
                .as_deref()
                .map(Revision::from_str)
                .transpose()
                .map_err(input_error)?;
            let limit = usize::try_from(limit).map_err(internal_error)?;
            match &state.store {
                Store::Lmdb(store) => store
                    .model_history(after, limit)
                    .map(|versions| {
                        versions
                            .into_iter()
                            .map(|version| ModelVersionOutput {
                                id: version.id.to_string(),
                                activated_at: version.activated_at.to_string(),
                                source: version.source,
                            })
                            .collect()
                    })
                    .map_err(lmdb_error),
                Store::Memory(store) => {
                    if limit == 0 || limit > 1_024 {
                        return Err(invalid_arg(
                            "model history limit must be between 1 and 1024",
                        ));
                    }
                    let history = store.model_history().map_err(memory_error)?;
                    let models = state
                        .models
                        .read()
                        .map_err(|_| internal_error("model registry lock is poisoned"))?;
                    history
                        .into_iter()
                        .filter(|(revision, _)| after.is_none_or(|after| *revision > after))
                        .take(limit)
                        .map(|(revision, id)| {
                            let model = models.get(&id).ok_or_else(|| {
                                Error::new(
                                    "WEAVE_MODEL_MISMATCH",
                                    "model source is unavailable for a retained revision",
                                )
                            })?;
                            Ok(ModelVersionOutput {
                                id: id.to_string(),
                                activated_at: revision.to_string(),
                                source: model.canonical_text(),
                            })
                        })
                        .collect()
                }
            }
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn write(
        &self,
        mutations: Vec<MutationInput>,
        expected_revision: Option<String>,
    ) -> napi::Result<String> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            if mutations.len() > state.limits.max_write_batch {
                return Err(invalid_arg(format!(
                    "mutation batch exceeds limit {}",
                    state.limits.max_write_batch
                )));
            }
            let mutations = mutations
                .into_iter()
                .map(mutation_from_input)
                .collect::<JsResult<Vec<_>>>()?;
            let (model, _) = state.latest_model()?;
            state
                .store
                .write(
                    &model,
                    expected_revision
                        .as_deref()
                        .map(parse_revision)
                        .transpose()?,
                    &mutations,
                )
                .map(|revision| revision.to_string())
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub fn check(
        &self,
        request: CheckInput,
        revision: Option<String>,
    ) -> napi::Result<DecisionOutput, &'static str> {
        let state = self.state()?;
        let request = check_from_input(request)?;
        let revision = revision
            .as_deref()
            .map(parse_revision)
            .transpose()?
            .map_or_else(
                || {
                    state
                        .store
                        .reader()
                        .latest_revision()
                        .map_err(evaluation_error)
                },
                Ok,
            )?;
        let model = state.model_for_revision(revision)?;
        let evaluator = Evaluator::new(&model, state.store.reader(), state.limits);
        let decision = evaluator
            .check(&request, revision)
            .map_err(evaluation_error)?;
        Ok(decision_output(&decision))
    }

    #[napi]
    pub async fn batch_check(
        &self,
        requests: Vec<CheckInput>,
        revision: Option<String>,
    ) -> napi::Result<Vec<BatchResultOutput>> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let requests = requests
                .into_iter()
                .map(check_from_input)
                .collect::<JsResult<Vec<_>>>()?;
            let revision = match revision {
                Some(value) => parse_revision(&value)?,
                None => state
                    .store
                    .reader()
                    .latest_revision()
                    .map_err(evaluation_error)?,
            };
            let model = state.model_for_revision(revision)?;
            let evaluator = Evaluator::new(&model, state.store.reader(), state.limits);
            evaluator
                .batch_check(&requests, revision)
                .map(|results| {
                    results
                        .iter()
                        .map(|result| match result.result() {
                            Ok(decision) => BatchResultOutput {
                                correlation_id: result.correlation_id().map(ToOwned::to_owned),
                                decision: Some(decision_output(decision)),
                                error: None,
                            },
                            Err(error) => BatchResultOutput {
                                correlation_id: result.correlation_id().map(ToOwned::to_owned),
                                decision: None,
                                error: Some(BatchErrorOutput {
                                    code: evaluation_code(error.kind()).to_owned(),
                                    message: error.to_string(),
                                }),
                            },
                        })
                        .collect()
                })
                .map_err(evaluation_error)
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn run_assertions(
        &self,
        source: String,
        revision: Option<String>,
    ) -> napi::Result<AssertionReportOutput> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let assertions = parse_model_assertions(&source).map_err(input_error)?;
            let revision = match revision {
                Some(value) => parse_revision(&value)?,
                None => state
                    .store
                    .reader()
                    .latest_revision()
                    .map_err(evaluation_error)?,
            };
            let model = state.model_for_revision(revision)?;
            let evaluator = Evaluator::new(&model, state.store.reader(), state.limits);
            let report = evaluator
                .run_assertions(&assertions, revision)
                .map_err(evaluation_error)?;
            Ok(AssertionReportOutput {
                compatible: report.compatible(),
                checked: u32::try_from(report.checked).unwrap_or(u32::MAX),
                failures: report
                    .failures
                    .into_iter()
                    .map(|failure| AssertionFailureOutput {
                        line: u32::try_from(failure.line).unwrap_or(u32::MAX),
                        expected: outcome_name(failure.expected).to_owned(),
                        actual: outcome_name(failure.actual).to_owned(),
                    })
                    .collect(),
            })
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn list_objects(&self, input: ListObjectsInput) -> napi::Result<ListPageOutput> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let tenant = TenantId::new(input.tenant).map_err(input_error)?;
            let subject = parse_entity(&input.subject)?;
            let context = context_from_input(input.context)?;
            let contextual_tuples = input
                .contextual_tuples
                .unwrap_or_default()
                .into_iter()
                .map(tuple_from_input)
                .collect::<JsResult<Vec<_>>>()?;
            let (cursor, revision) = match input.cursor {
                Some(cursor) => {
                    let cursor = decode_list_cursor(&cursor)?;
                    let revision = cursor.revision();
                    (Some(cursor), revision)
                }
                None => {
                    let revision = state
                        .store
                        .reader()
                        .latest_revision()
                        .map_err(evaluation_error)?;
                    (None, revision)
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
            .with_context(context)
            .with_contextual_tuples(contextual_tuples);
            let model = state.model_for_revision(revision)?;
            let evaluator = Evaluator::new(&model, state.store.reader(), state.limits);
            let page = evaluator
                .list_objects(&request, revision)
                .map_err(evaluation_error)?;
            Ok(ListPageOutput {
                objects: page.objects().iter().map(ToString::to_string).collect(),
                revision: page.revision().to_string(),
                next_cursor: page.next_cursor().map(encode_list_cursor),
            })
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn list_subjects(
        &self,
        input: ListSubjectsInput,
    ) -> napi::Result<ListSubjectsPageOutput> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let context = context_from_input(input.context)?;
            let contextual_tuples = input
                .contextual_tuples
                .unwrap_or_default()
                .into_iter()
                .map(tuple_from_input)
                .collect::<JsResult<Vec<_>>>()?;
            let (cursor, revision) = match input.cursor {
                Some(cursor) => {
                    let cursor = decode_subject_cursor(&cursor)?;
                    let revision = cursor.revision();
                    (Some(cursor), revision)
                }
                None => {
                    let revision = state
                        .store
                        .reader()
                        .latest_revision()
                        .map_err(evaluation_error)?;
                    (None, revision)
                }
            };
            let request = ListSubjectsRequest::new(
                TenantId::new(input.tenant).map_err(input_error)?,
                parse_entity(&input.resource)?,
                input.permission,
                input.subject_type,
                usize::try_from(input.page_size).map_err(internal_error)?,
                cursor,
            )
            .map_err(input_error)?
            .with_context(context)
            .with_contextual_tuples(contextual_tuples);
            let model = state.model_for_revision(revision)?;
            let evaluator = Evaluator::new(&model, state.store.reader(), state.limits);
            let page = evaluator
                .list_subjects(&request, revision)
                .map_err(evaluation_error)?;
            Ok(ListSubjectsPageOutput {
                wildcard: page.wildcard(),
                subjects: page.subjects().iter().map(ToString::to_string).collect(),
                revision: page.revision().to_string(),
                next_cursor: page.next_cursor().map(encode_subject_cursor),
            })
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn read_relationships(
        &self,
        input: RelationshipFilterInput,
        revision: Option<String>,
        page_size: u32,
        cursor: Option<String>,
    ) -> napi::Result<RelationshipPageOutput> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let page_size = usize::try_from(page_size).map_err(internal_error)?;
            if page_size == 0 || page_size > state.limits.max_page_size {
                return Err(invalid_arg(format!(
                    "pageSize must be between 1 and {}",
                    state.limits.max_page_size
                )));
            }
            let filter = relationship_filter_from_input(input)?;
            let requested_revision = revision.as_deref().map(parse_revision).transpose()?;
            let (after, revision) = match cursor {
                Some(cursor) => {
                    let (cursor_revision, cursor_filter, after) =
                        decode_relationship_cursor(&cursor)?;
                    if cursor_filter != filter
                        || requested_revision.is_some_and(|value| value != cursor_revision)
                    {
                        return Err(invalid_arg(
                            "relationship cursor belongs to a different query",
                        ));
                    }
                    (Some(after), cursor_revision)
                }
                None => {
                    let revision = requested_revision.map_or_else(
                        || {
                            state
                                .store
                                .reader()
                                .latest_revision()
                                .map_err(evaluation_error)
                        },
                        Ok,
                    )?;
                    (None, revision)
                }
            };
            let snapshot = state
                .store
                .reader()
                .snapshot(revision)
                .map_err(evaluation_error)?;
            let mut tuples = snapshot
                .read_relationships(&filter, after.as_ref(), page_size.saturating_add(1))
                .map_err(evaluation_error)?;
            let has_more = tuples.len() > page_size;
            tuples.truncate(page_size);
            let next_cursor = if has_more {
                tuples
                    .last()
                    .map(|tuple| encode_relationship_cursor(revision, &filter, tuple))
            } else {
                None
            };
            Ok(RelationshipPageOutput {
                relationships: tuples.iter().map(tuple_output).collect(),
                revision: revision.to_string(),
                next_cursor,
            })
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn delete_relationships(
        &self,
        input: RelationshipFilterInput,
        expected_revision: Option<String>,
    ) -> napi::Result<String> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let filter = relationship_filter_from_input(input)?;
            let expected = expected_revision
                .as_deref()
                .map(parse_revision)
                .transpose()?
                .map_or_else(
                    || {
                        state
                            .store
                            .reader()
                            .latest_revision()
                            .map_err(evaluation_error)
                    },
                    Ok,
                )?;
            let snapshot = state
                .store
                .reader()
                .snapshot(expected)
                .map_err(evaluation_error)?;
            let tuples = snapshot
                .read_relationships(
                    &filter,
                    None,
                    state.limits.max_write_batch.saturating_add(1),
                )
                .map_err(evaluation_error)?;
            if tuples.len() > state.limits.max_write_batch {
                return Err(invalid_arg(format!(
                    "filtered delete exceeds limit {}; narrow the filter",
                    state.limits.max_write_batch
                )));
            }
            drop(snapshot);
            let mutations = tuples.into_iter().map(Mutation::Delete).collect::<Vec<_>>();
            let model = state.model_for_revision(expected)?;
            state
                .store
                .write(&model, Some(expected), &mutations)
                .map(|revision| revision.to_string())
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn backup(&self, path: String) -> napi::Result<String> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || match &state.store {
            Store::Lmdb(store) => store
                .backup(path)
                .map(|revision| revision.to_string())
                .map_err(lmdb_error),
            Store::Memory(_) => Err(invalid_arg("memory storage cannot be backed up")),
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn export_logical(
        &self,
        path: String,
        revision: Option<String>,
    ) -> napi::Result<LogicalExportOutput> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || {
            let revision = revision.as_deref().map(parse_revision).transpose()?;
            match &state.store {
                Store::Lmdb(store) => store
                    .export_logical(path, revision)
                    .map(|manifest| LogicalExportOutput {
                        format_version: manifest.format_version,
                        revision: manifest.revision.to_string(),
                        tuples: manifest.tuples as f64,
                        digest: hex_bytes(&manifest.digest),
                    })
                    .map_err(lmdb_error),
                Store::Memory(_) => Err(invalid_arg(
                    "memory storage cannot publish a logical export",
                )),
            }
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn prune_history(&self) -> napi::Result<String> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || match &state.store {
            Store::Lmdb(store) => store
                .prune_history()
                .map(|revision| revision.to_string())
                .map_err(lmdb_error),
            Store::Memory(_) => Err(invalid_arg("memory storage has no disk history")),
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn verify_integrity(
        &self,
        full: Option<bool>,
    ) -> napi::Result<IntegrityReportOutput> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        let full = full.unwrap_or(false);
        spawn_blocking(move || match &state.store {
            Store::Lmdb(store) => store
                .verify_integrity(full)
                .map(|report| IntegrityReportOutput {
                    healthy: report.healthy,
                    full,
                    checked_records: report.live_tuples.saturating_add(report.history_records)
                        as f64,
                    findings: report.findings,
                    truncated: report.findings_truncated,
                })
                .map_err(lmdb_error),
            Store::Memory(_) => Err(invalid_arg("memory storage has no disk indexes")),
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub async fn clear_stale_readers(&self) -> napi::Result<f64> {
        let state = Arc::clone(self.state().map_err(async_error)?);
        spawn_blocking(move || match &state.store {
            Store::Lmdb(store) => store
                .clear_stale_readers()
                .map(|count| count as f64)
                .map_err(lmdb_error),
            Store::Memory(_) => Err(invalid_arg("memory storage has no reader table")),
        })
        .await
        .map_err(|error| async_error(join_error(error)))?
        .map_err(async_error)
    }

    #[napi]
    pub fn storage_stats(&self) -> napi::Result<StorageStatsOutput, &'static str> {
        let state = self.state()?;
        let stats = match &state.store {
            Store::Lmdb(store) => store.stats().map_err(lmdb_error)?,
            Store::Memory(_) => return Err(invalid_arg("memory storage has no disk statistics")),
        };
        Ok(StorageStatsOutput {
            schema_version: stats.schema_version as f64,
            latest_revision: stats.latest_revision.to_string(),
            oldest_relationship_revision: stats.oldest_relationship_revision.to_string(),
            retained_revisions: stats.retained_revisions as f64,
            live_tuples: stats.live_tuples as f64,
            max_history_revisions: stats.max_history_revisions as f64,
            max_readers: stats.max_readers,
            readers: stats.readers,
            expiration_records: stats.expiration_records as f64,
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
            let store = LmdbStore::open_with_options(path, model, options);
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
        max_contextual_tuples: positive_usize(
            input.max_contextual_tuples,
            defaults.max_contextual_tuples,
            "maxContextualTuples",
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
    let CheckInput {
        tenant,
        subject,
        permission,
        resource,
        context,
        contextual_tuples,
        correlation_id,
    } = input;
    let mut request = CheckRequest::new(
        TenantId::new(tenant).map_err(input_error)?,
        parse_entity(&subject)?,
        permission,
        parse_entity(&resource)?,
    )
    .map_err(input_error)?
    .with_context(context_from_input(context)?)
    .with_contextual_tuples(
        contextual_tuples
            .unwrap_or_default()
            .into_iter()
            .map(tuple_from_input)
            .collect::<JsResult<Vec<_>>>()?,
    );
    if let Some(correlation_id) = correlation_id {
        request = request
            .with_correlation_id(correlation_id)
            .map_err(input_error)?;
    }
    Ok(request)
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
        outcome: outcome_name(decision.outcome()).to_owned(),
        allowed: decision.allowed(),
        revision: decision.revision().to_string(),
        witness: decision.witness().iter().map(ToString::to_string).collect(),
        witness_truncated: decision.witness_truncated(),
        cost: cost_output(decision.cost()),
    }
}

const fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Allow => "allow",
        Outcome::Deny => "deny",
        Outcome::Indeterminate => "indeterminate",
    }
}

fn model_info_output(model: &AuthIr) -> ModelInfoOutput {
    ModelInfoOutput {
        id: model.id().to_string(),
        language_version: model.language_version(),
        source: model.canonical_text(),
    }
}

fn activation_report_output(
    report: weave_core::ModelCompatibilityReport,
) -> ActivationReportOutput {
    ActivationReportOutput {
        checked_shapes: report.checked_shapes as f64,
        checked_tuples: report.checked_tuples as f64,
        incompatible_tuples: report.incompatible_tuples as f64,
        samples: report.samples,
    }
}

fn cost_output(cost: EvaluationCost) -> EvaluationCostOutput {
    EvaluationCostOutput {
        work: u32::try_from(cost.work).unwrap_or(u32::MAX),
        tuples_read: u32::try_from(cost.tuples_read).unwrap_or(u32::MAX),
        max_depth: u32::try_from(cost.max_depth).unwrap_or(u32::MAX),
    }
}

const CURSOR_PREFIX: &str = "wv1_";
const OBJECT_CURSOR: u8 = 1;
const SUBJECT_CURSOR: u8 = 2;
const RELATIONSHIP_CURSOR: u8 = 3;

fn encode_list_cursor(cursor: &ListCursor) -> String {
    encode_cursor(
        OBJECT_CURSOR,
        &[
            cursor.revision().to_string(),
            cursor.last_id().to_owned(),
            cursor.tenant().to_string(),
            cursor.subject().to_string(),
            cursor.permission().to_string(),
            cursor.object_type().to_string(),
        ],
    )
}

fn decode_list_cursor(value: &str) -> JsResult<ListCursor> {
    let fields = decode_cursor(value, OBJECT_CURSOR, 6)?;
    ListCursor::new(
        parse_revision(&fields[0])?,
        &fields[1],
        TenantId::new(&fields[2]).map_err(input_error)?,
        parse_entity(&fields[3])?,
        &fields[4],
        &fields[5],
    )
    .map_err(input_error)
}

fn encode_subject_cursor(cursor: &ListSubjectsCursor) -> String {
    encode_cursor(
        SUBJECT_CURSOR,
        &[
            cursor.revision().to_string(),
            cursor.last_id().to_owned(),
            cursor.tenant().to_string(),
            cursor.resource().to_string(),
            cursor.permission().to_string(),
            cursor.subject_type().to_string(),
            u8::from(cursor.wildcard()).to_string(),
        ],
    )
}

fn decode_subject_cursor(value: &str) -> JsResult<ListSubjectsCursor> {
    let fields = decode_cursor(value, SUBJECT_CURSOR, 7)?;
    let wildcard = match fields[6].as_str() {
        "0" => false,
        "1" => true,
        _ => return Err(invalid_arg("cursor has an invalid wildcard mode")),
    };
    ListSubjectsCursor::new(
        parse_revision(&fields[0])?,
        &fields[1],
        TenantId::new(&fields[2]).map_err(input_error)?,
        parse_entity(&fields[3])?,
        &fields[4],
        &fields[5],
        wildcard,
    )
    .map_err(input_error)
}

fn encode_relationship_cursor(
    revision: AuthorizationRevision,
    filter: &RelationshipFilter,
    tuple: &RelationshipTuple,
) -> String {
    encode_cursor(
        RELATIONSHIP_CURSOR,
        &[
            revision.to_string(),
            filter.tenant().to_string(),
            filter
                .resource()
                .map(ToString::to_string)
                .unwrap_or_default(),
            filter
                .relation()
                .map(ToString::to_string)
                .unwrap_or_default(),
            filter
                .subject()
                .map(ToString::to_string)
                .unwrap_or_default(),
            tuple.resource().to_string(),
            tuple.relation().to_string(),
            tuple.subject().to_string(),
        ],
    )
}

fn decode_relationship_cursor(
    value: &str,
) -> JsResult<(AuthorizationRevision, RelationshipFilter, RelationshipTuple)> {
    let fields = decode_cursor(value, RELATIONSHIP_CURSOR, 8)?;
    let revision = parse_revision(&fields[0])?;
    let mut filter = RelationshipFilter::new(TenantId::new(&fields[1]).map_err(input_error)?);
    if !fields[2].is_empty() {
        filter = filter.with_resource(parse_entity(&fields[2])?);
    }
    if !fields[3].is_empty() {
        filter = filter.with_relation(&fields[3]).map_err(input_error)?;
    }
    if !fields[4].is_empty() {
        filter = filter.with_subject(parse_entity(&fields[4])?);
    }
    let tuple = RelationshipTuple::new(
        filter.tenant().clone(),
        parse_entity(&fields[5])?,
        &fields[6],
        parse_entity(&fields[7])?,
    )
    .map_err(input_error)?;
    Ok((revision, filter, tuple))
}

fn encode_cursor(kind: u8, fields: &[String]) -> String {
    let mut bytes = Vec::with_capacity(
        3 + fields
            .iter()
            .map(|field| field.len().saturating_add(2))
            .sum::<usize>(),
    );
    bytes.extend_from_slice(&[1, kind, u8::try_from(fields.len()).unwrap_or(u8::MAX)]);
    for field in fields {
        let length = u16::try_from(field.len()).unwrap_or(u16::MAX);
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(&field.as_bytes()[..usize::from(length)]);
    }
    let mut output = String::with_capacity(CURSOR_PREFIX.len() + bytes.len() * 2);
    output.push_str(CURSOR_PREFIX);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn decode_cursor(value: &str, kind: u8, count: usize) -> JsResult<Vec<String>> {
    let encoded = value
        .strip_prefix(CURSOR_PREFIX)
        .ok_or_else(|| invalid_arg("cursor version is unsupported"))?;
    if encoded.len() > 32_768 || encoded.len() % 2 != 0 {
        return Err(invalid_arg("cursor is malformed"));
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    for pair in encoded.as_bytes().chunks_exact(2) {
        let pair = std::str::from_utf8(pair).map_err(internal_error)?;
        bytes.push(u8::from_str_radix(pair, 16).map_err(|_| invalid_arg("cursor is malformed"))?);
    }
    if bytes.get(..3) != Some(&[1, kind, u8::try_from(count).unwrap_or(u8::MAX)]) {
        return Err(invalid_arg(
            "cursor kind or version does not match this operation",
        ));
    }
    let mut offset = 3;
    let mut fields = Vec::with_capacity(count);
    for _ in 0..count {
        let length_bytes = bytes
            .get(offset..offset + 2)
            .ok_or_else(|| invalid_arg("cursor is truncated"))?;
        let length = usize::from(u16::from_be_bytes([length_bytes[0], length_bytes[1]]));
        offset += 2;
        let field = bytes
            .get(offset..offset + length)
            .ok_or_else(|| invalid_arg("cursor is truncated"))?;
        fields.push(
            std::str::from_utf8(field)
                .map_err(|_| invalid_arg("cursor contains invalid text"))?
                .to_owned(),
        );
        offset += length;
    }
    if offset != bytes.len() {
        return Err(invalid_arg("cursor has trailing data"));
    }
    Ok(fields)
}

fn model_error(error: ModelError) -> JsError {
    Error::new("WEAVE_MODEL_INVALID", error.to_string())
}

fn input_error(error: InputError) -> JsError {
    Error::new("WEAVE_INVALID_ARGUMENT", error.to_string())
}

fn evaluation_error(error: EvaluationError) -> JsError {
    Error::new(evaluation_code(error.kind()), error.to_string())
}

fn evaluation_code(kind: EvaluationErrorKind) -> &'static str {
    match kind {
        EvaluationErrorKind::InvalidRequest => "WEAVE_INVALID_ARGUMENT",
        EvaluationErrorKind::BudgetExceeded => "WEAVE_BUDGET_EXCEEDED",
        EvaluationErrorKind::RevisionUnavailable => "WEAVE_REVISION_UNAVAILABLE",
        EvaluationErrorKind::ModelMismatch => "WEAVE_MODEL_MISMATCH",
        EvaluationErrorKind::UnindexedList => "WEAVE_UNINDEXED_LIST",
        EvaluationErrorKind::StoreUnavailable => "WEAVE_STORE_UNAVAILABLE",
        EvaluationErrorKind::StorageCapacity => "WEAVE_STORAGE_CAPACITY",
        EvaluationErrorKind::ReadersExhausted => "WEAVE_READERS_EXHAUSTED",
        EvaluationErrorKind::ReopenRequired => "WEAVE_REOPEN_REQUIRED",
        EvaluationErrorKind::CorruptStore => "WEAVE_CORRUPT_STORE",
        EvaluationErrorKind::IncompatibleStore => "WEAVE_INCOMPATIBLE_STORE",
        EvaluationErrorKind::PermissionDenied => "WEAVE_PERMISSION_DENIED",
    }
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
    let code = match &error {
        LmdbError::BackupDestinationExists => "WEAVE_BACKUP_EXISTS",
        LmdbError::UnsafeBackupDestination => "WEAVE_UNSAFE_BACKUP_PATH",
        LmdbError::InvalidBackup(_) => "WEAVE_INVALID_BACKUP",
        LmdbError::RestoreTargetNotEmpty => "WEAVE_RESTORE_TARGET_NOT_EMPTY",
        LmdbError::LogicalExportDestinationExists => "WEAVE_LOGICAL_EXPORT_EXISTS",
        LmdbError::InvalidLogicalExport(_) => "WEAVE_INVALID_LOGICAL_EXPORT",
        LmdbError::LogicalImportTargetNotEmpty => "WEAVE_LOGICAL_IMPORT_TARGET_NOT_EMPTY",
        LmdbError::RevisionConflict { .. } => "WEAVE_REVISION_CONFLICT",
        LmdbError::RevisionExhausted => "WEAVE_REVISION_EXHAUSTED",
        LmdbError::ModelMismatch => "WEAVE_MODEL_MISMATCH",
        LmdbError::ModelIncompatible { .. } => "WEAVE_MODEL_INCOMPATIBLE",
        LmdbError::MissingModelSource(_) => "WEAVE_MODEL_SOURCE_MISSING",
        _ => match error.kind() {
            LmdbErrorKind::Invalid => "WEAVE_INVALID_ARGUMENT",
            LmdbErrorKind::Conflict => "WEAVE_REVISION_CONFLICT",
            LmdbErrorKind::Capacity => "WEAVE_STORAGE_CAPACITY",
            LmdbErrorKind::Readers => "WEAVE_READERS_EXHAUSTED",
            LmdbErrorKind::ReopenRequired => "WEAVE_REOPEN_REQUIRED",
            LmdbErrorKind::Corruption => "WEAVE_CORRUPT_STORE",
            LmdbErrorKind::Incompatible => "WEAVE_INCOMPATIBLE_STORE",
            LmdbErrorKind::Permission => "WEAVE_PERMISSION_DENIED",
            LmdbErrorKind::Io => "WEAVE_STORE_UNAVAILABLE",
            LmdbErrorKind::Model => "WEAVE_MODEL_MISMATCH",
        },
    };
    Error::new(code, error.to_string())
}

fn internal_error(error: impl std::fmt::Display) -> JsError {
    Error::new("WEAVE_INTERNAL", error.to_string())
}

fn join_error(error: impl std::fmt::Display) -> JsError {
    Error::new("WEAVE_ASYNC_FAILED", error.to_string())
}

fn async_error(error: JsError) -> Error {
    Error::new(
        Status::GenericFailure,
        format!("[{}] {}", error.status, error.reason),
    )
}

fn invalid_arg(message: impl Into<String>) -> JsError {
    Error::new("WEAVE_INVALID_ARGUMENT", message.into())
}
