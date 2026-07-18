//! Deterministic authorization semantics for Project Weave.
//!
//! This crate is deliberately independent of storage, networking, clocks, and
//! language bindings. It owns validated domain types and canonical AuthIR.

mod domain;
mod error;
mod evaluator;
mod model;
mod parser;

pub use domain::{
    ContextValue, EntityRef, Mutation, RelationshipTuple, RequestContext, Revision, TenantId,
};
pub use error::{
    EvaluationError, EvaluationErrorKind, InputError, InputErrorKind, ModelError, ModelErrorKind,
    ReadError, ReadErrorKind,
};
pub use evaluator::{
    CheckRequest, Decision, EvaluationCost, EvaluationLimits, Evaluator, ListCursor,
    ListObjectsRequest, ListPage, Outcome, RelationshipReader,
};
pub use model::{
    AuthIr, Condition, ContextField, ContextSchema, ContextValueType, EntityType, IrExpression,
    Name, Relation, SubjectType, compile_model,
};
