//! Deterministic authorization semantics for Project Weave.
//!
//! This crate is deliberately independent of storage, networking, clocks, and
//! language bindings. It owns validated domain types and canonical AuthIR.

mod domain;
mod error;
mod evaluator;
mod memory;
mod model;
mod parser;
mod storage;

/// Maximum UTF-8 bytes accepted by the model compiler.
pub const MAX_MODEL_SOURCE_BYTES: usize = 256 * 1024;
/// Hard upper bound for one atomic backend write.
pub const MAX_WRITE_BATCH: usize = 100_000;

pub use domain::{
    AuthorizationRevision, EntityRef, ModelId, Mutation, RelationshipFilter, RelationshipTuple,
    RequestContext, Revision, TenantId,
};
pub use error::{
    EvaluationError, EvaluationErrorKind, InputError, InputErrorKind, ModelError, ModelErrorKind,
};
pub use evaluator::{
    CheckRequest, Decision, EvaluationCost, EvaluationLimits, Evaluator, ListCursor,
    ListObjectsRequest, ListPage, Outcome,
};
pub use memory::{MemoryError, MemoryStore};
pub use model::{
    AuthIr, Condition, ContextSchema, EntityType, IrExpression, Name, Relation, SubjectType,
    compile_model,
};
pub use storage::{RelationshipReader, RelationshipSnapshot};
