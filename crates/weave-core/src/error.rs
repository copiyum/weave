use std::error::Error;
use std::fmt::{self, Display, Formatter};

/// Broad category for a model compilation failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelErrorKind {
    /// The source cannot be tokenized or parsed.
    Syntax,
    /// A model identifier violates the public naming contract.
    InvalidName,
    /// A type, relation, or permission is declared more than once.
    DuplicateDefinition,
    /// A declaration references an entity type that does not exist.
    UnknownType,
    /// A declaration references a relation that does not exist.
    UnknownRelation,
    /// A declaration references a permission that does not exist.
    UnknownPermission,
    /// A traversal cannot have one deterministic typed meaning.
    InvalidTraversal,
    /// A bare expression name could refer to more than one declaration.
    AmbiguousReference,
    /// A permission depends negatively on itself through a cycle.
    NonStratifiedRecursion,
    /// A condition references an undeclared context or condition.
    UnknownCondition,
    /// A condition uses an unsupported or mismatched context field type.
    InvalidCondition,
    /// The source or compiled definition graph exceeds hard safety bounds.
    ModelTooLarge,
}

/// Safe, structured diagnostic returned while compiling a model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelError {
    kind: ModelErrorKind,
    message: String,
    line: usize,
    column: usize,
}

impl ModelError {
    pub(crate) fn new(
        kind: ModelErrorKind,
        message: impl Into<String>,
        line: usize,
        column: usize,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            line,
            column,
        }
    }

    pub(crate) fn semantic(kind: ModelErrorKind, message: impl Into<String>) -> Self {
        Self::new(kind, message, 0, 0)
    }

    /// Returns the machine-readable error category.
    #[must_use]
    pub const fn kind(&self) -> ModelErrorKind {
        self.kind
    }

    /// Returns a safe human-readable diagnostic.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Returns the one-based source line, or zero for a semantic diagnostic.
    #[must_use]
    pub const fn line(&self) -> usize {
        self.line
    }

    /// Returns the one-based source column, or zero for a semantic diagnostic.
    #[must_use]
    pub const fn column(&self) -> usize {
        self.column
    }
}

impl Display for ModelError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(formatter, "{}", self.message)
        } else {
            write!(
                formatter,
                "{} at {}:{}",
                self.message, self.line, self.column
            )
        }
    }
}

impl Error for ModelError {}

/// Broad category for invalid data supplied to the public domain API.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputErrorKind {
    /// A model or relation identifier is invalid.
    InvalidName,
    /// A tenant identifier is empty or too long.
    InvalidTenant,
    /// An entity identifier is empty or too long.
    InvalidEntityId,
    /// A resource was supplied with a subject-set relation.
    InvalidResource,
    /// A tuple references an undeclared entity type.
    UnknownType,
    /// A tuple references an undeclared relation.
    UnknownRelation,
    /// A tuple subject is not allowed by the relation definition.
    InvalidSubjectType,
    /// An authorization revision token is malformed.
    InvalidRevision,
    /// A user-owned model assertion is malformed.
    InvalidAssertion,
}

/// Safe validation failure for entities, tenants, tuples, and requests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputError {
    kind: InputErrorKind,
    message: String,
}

impl InputError {
    pub(crate) fn new(kind: InputErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Returns the machine-readable error category.
    #[must_use]
    pub const fn kind(&self) -> InputErrorKind {
        self.kind
    }

    /// Returns a safe human-readable diagnostic.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl Display for InputError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for InputError {}

/// Broad category for a decision evaluation failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvaluationErrorKind {
    /// The check or list request is invalid for the compiled model.
    InvalidRequest,
    /// Configured depth, work, or result bounds were exhausted.
    BudgetExceeded,
    /// The required exact relationship snapshot is unavailable.
    RevisionUnavailable,
    /// The requested revision belongs to another authorization model.
    ModelMismatch,
    /// ListObjects cannot derive a complete candidate set from indexes.
    UnindexedList,
    /// The relationship source failed.
    StoreUnavailable,
    /// The backend has no remaining capacity.
    StorageCapacity,
    /// The backend has no free reader slots.
    ReadersExhausted,
    /// The backend map changed and this handle must be reopened.
    ReopenRequired,
    /// Durable store bytes or indexes are corrupt.
    CorruptStore,
    /// Durable storage format is incompatible.
    IncompatibleStore,
    /// Filesystem permissions rejected storage access.
    PermissionDenied,
}

/// Safe failure returned when a decision cannot be completely evaluated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvaluationError {
    kind: EvaluationErrorKind,
    message: String,
}

impl EvaluationError {
    pub(crate) fn new(kind: EvaluationErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Creates a storage failure without exposing backend-specific internals.
    pub fn store_unavailable(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::StoreUnavailable, message)
    }

    /// Creates an invalid-request failure at a storage boundary.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::InvalidRequest, message)
    }

    /// Creates a capacity exhaustion failure.
    pub fn storage_capacity(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::StorageCapacity, message)
    }

    /// Creates a reader-slot exhaustion failure.
    pub fn readers_exhausted(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::ReadersExhausted, message)
    }

    /// Creates a failure requiring the current backend handle to reopen.
    pub fn reopen_required(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::ReopenRequired, message)
    }

    /// Creates a durable corruption failure.
    pub fn corrupt_store(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::CorruptStore, message)
    }

    /// Creates a storage-format incompatibility failure.
    pub fn incompatible_store(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::IncompatibleStore, message)
    }

    /// Creates a filesystem permission failure.
    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::PermissionDenied, message)
    }

    /// Creates an error for a revision no longer retained by a backend.
    pub fn revision_unavailable(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::RevisionUnavailable, message)
    }

    /// Creates an error for a revision paired with the wrong model.
    pub fn model_mismatch(message: impl Into<String>) -> Self {
        Self::new(EvaluationErrorKind::ModelMismatch, message)
    }

    /// Returns the machine-readable error category.
    #[must_use]
    pub const fn kind(&self) -> EvaluationErrorKind {
        self.kind
    }

    /// Returns a safe human-readable diagnostic.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl Display for EvaluationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for EvaluationError {}
