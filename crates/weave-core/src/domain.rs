use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use crate::error::{InputError, InputErrorKind};
use crate::model::Name;

/// Typed scalar value supplied with an authorization request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextValue {
    /// Boolean request attribute.
    Bool(bool),
    /// UTF-8 string request attribute.
    String(String),
    /// Signed integer request attribute.
    Integer(i64),
}

/// Deterministic request-scoped condition inputs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RequestContext(BTreeMap<Name, ContextValue>);

impl RequestContext {
    /// Creates an empty context.
    #[must_use]
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Inserts or replaces a typed context value.
    pub fn insert(
        &mut self,
        name: impl Into<String>,
        value: ContextValue,
    ) -> Result<Option<ContextValue>, InputError> {
        Ok(self.0.insert(Name::new(name.into())?, value))
    }

    /// Returns a context value by validated field name.
    #[must_use]
    pub fn get(&self, name: &Name) -> Option<&ContextValue> {
        self.0.get(name)
    }
}

/// Validated tenant boundary carried by every tuple and request.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TenantId(String);

impl TenantId {
    /// Creates a tenant identifier between 1 and 128 Unicode scalar values.
    pub fn new(value: impl Into<String>) -> Result<Self, InputError> {
        let value = value.into();
        let length = value.chars().count();
        if (1..=128).contains(&length) {
            Ok(Self(value))
        } else {
            Err(InputError::new(
                InputErrorKind::InvalidTenant,
                "tenant identifier must contain between 1 and 128 characters",
            ))
        }
    }

    /// Returns the identifier as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for TenantId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A typed entity or subject set such as `user:alice` or `group:eng#member`.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EntityRef {
    kind: Name,
    id: String,
    relation: Option<Name>,
}

impl EntityRef {
    /// Creates an entity reference without a subject-set relation.
    pub fn new(kind: impl Into<String>, id: impl Into<String>) -> Result<Self, InputError> {
        Self::with_optional_relation(kind.into(), id.into(), None)
    }

    /// Creates a subject-set reference such as `group:eng#member`.
    pub fn subject_set(
        kind: impl Into<String>,
        id: impl Into<String>,
        relation: impl Into<String>,
    ) -> Result<Self, InputError> {
        Self::with_optional_relation(kind.into(), id.into(), Some(relation.into()))
    }

    fn with_optional_relation(
        kind: String,
        id: String,
        relation: Option<String>,
    ) -> Result<Self, InputError> {
        let id_length = id.chars().count();
        if !(1..=512).contains(&id_length) {
            return Err(InputError::new(
                InputErrorKind::InvalidEntityId,
                "entity identifier must contain between 1 and 512 characters",
            ));
        }

        Ok(Self {
            kind: Name::new(kind)?,
            id,
            relation: relation.map(Name::new).transpose()?,
        })
    }

    /// Returns the entity type.
    #[must_use]
    pub const fn kind(&self) -> &Name {
        &self.kind
    }

    /// Returns the external entity identifier.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the subject-set relation, when present.
    #[must_use]
    pub const fn relation(&self) -> Option<&Name> {
        self.relation.as_ref()
    }

    pub(crate) fn without_relation(&self) -> Self {
        Self {
            kind: self.kind.clone(),
            id: self.id.clone(),
            relation: None,
        }
    }
}

impl Display for EntityRef {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.kind, self.id)?;
        if let Some(relation) = &self.relation {
            write!(formatter, "#{relation}")?;
        }
        Ok(())
    }
}

/// One stored relationship edge.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct RelationshipTuple {
    tenant: TenantId,
    resource: EntityRef,
    relation: Name,
    subject: EntityRef,
}

impl RelationshipTuple {
    /// Creates a tuple after validating its structural fields.
    pub fn new(
        tenant: TenantId,
        resource: EntityRef,
        relation: impl Into<String>,
        subject: EntityRef,
    ) -> Result<Self, InputError> {
        if resource.relation.is_some() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a tuple resource cannot be a subject set",
            ));
        }
        Ok(Self {
            tenant,
            resource,
            relation: Name::new(relation.into())?,
            subject,
        })
    }

    /// Returns the tuple tenant.
    #[must_use]
    pub const fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    /// Returns the resource side of the edge.
    #[must_use]
    pub const fn resource(&self) -> &EntityRef {
        &self.resource
    }

    /// Returns the stored relation.
    #[must_use]
    pub const fn relation(&self) -> &Name {
        &self.relation
    }

    /// Returns the subject or subject set.
    #[must_use]
    pub const fn subject(&self) -> &EntityRef {
        &self.subject
    }
}

impl Display for RelationshipTuple {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}#{}@{}",
            self.resource, self.relation, self.subject
        )
    }
}

/// Monotonic in-memory relationship snapshot identifier.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Revision(u64);

impl Revision {
    /// Initial empty-store revision.
    pub const INITIAL: Self = Self(0);

    /// Creates a revision from its monotonic numeric value.
    #[must_use]
    pub const fn from_u64(value: u64) -> Self {
        Self(value)
    }

    /// Returns the monotonic numeric value.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl Display for Revision {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "r{}", self.0)
    }
}

impl FromStr for Revision {
    type Err = InputError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let number = value.strip_prefix('r').ok_or_else(|| {
            InputError::new(InputErrorKind::InvalidName, "revision must start with `r`")
        })?;
        let revision = number.parse::<u64>().map_err(|_| {
            InputError::new(
                InputErrorKind::InvalidName,
                "revision must contain an unsigned integer after `r`",
            )
        })?;
        Ok(Self(revision))
    }
}

/// Atomic relationship mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Mutation {
    /// Insert the tuple if it does not exist.
    Touch(RelationshipTuple),
    /// Remove the tuple if it exists.
    Delete(RelationshipTuple),
}

impl Mutation {
    /// Returns the affected tuple.
    #[must_use]
    pub const fn tuple(&self) -> &RelationshipTuple {
        match self {
            Self::Touch(tuple) | Self::Delete(tuple) => tuple,
        }
    }
}
