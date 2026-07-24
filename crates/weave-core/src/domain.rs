use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use crate::error::{InputError, InputErrorKind};
use crate::model::Name;

/// Stable identity of one canonical, immutable authorization model.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ModelId([u8; 32]);

impl ModelId {
    /// Reconstructs an identifier stored by a durable backend.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the binary identifier used by durable backends.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Display for ModelId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("m")?;
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for ModelId {
    type Err = InputError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let hex = value.strip_prefix('m').ok_or_else(|| {
            InputError::new(
                InputErrorKind::InvalidRevision,
                "model ID must start with `m`",
            )
        })?;
        if hex.len() != 64 {
            return Err(InputError::new(
                InputErrorKind::InvalidRevision,
                "model ID must contain 64 lowercase hexadecimal characters",
            ));
        }
        let mut bytes = [0_u8; 32];
        for (index, pair) in hex.as_bytes().chunks_exact(2).enumerate() {
            let high = hex_digit(pair[0]).ok_or_else(invalid_model_id)?;
            let low = hex_digit(pair[1]).ok_or_else(invalid_model_id)?;
            bytes[index] = (high << 4) | low;
        }
        Ok(Self(bytes))
    }
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn invalid_model_id() -> InputError {
    InputError::new(
        InputErrorKind::InvalidRevision,
        "model ID must contain 64 lowercase hexadecimal characters",
    )
}

/// Deterministic boolean request-scoped condition inputs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RequestContext(BTreeMap<Name, bool>);

impl RequestContext {
    /// Creates an empty context.
    #[must_use]
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Inserts or replaces a boolean context value.
    pub fn insert(
        &mut self,
        name: impl Into<String>,
        value: bool,
    ) -> Result<Option<bool>, InputError> {
        Ok(self.0.insert(Name::new(name.into())?, value))
    }

    /// Returns a context value by validated field name.
    #[must_use]
    pub fn get(&self, name: &Name) -> Option<bool> {
        self.0.get(name).copied()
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

    /// Creates a type-bound wildcard subject such as `user:*`.
    pub fn wildcard(kind: impl Into<String>) -> Result<Self, InputError> {
        Self::new(kind, "*")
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

    /// Returns whether this reference denotes every subject of its type.
    #[must_use]
    pub fn is_wildcard(&self) -> bool {
        self.id == "*"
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

/// Tenant-scoped relationship query and deletion filter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelationshipFilter {
    tenant: TenantId,
    resource: Option<EntityRef>,
    relation: Option<Name>,
    subject: Option<EntityRef>,
}

impl RelationshipFilter {
    /// Creates a filter scoped to one tenant.
    #[must_use]
    pub const fn new(tenant: TenantId) -> Self {
        Self {
            tenant,
            resource: None,
            relation: None,
            subject: None,
        }
    }

    /// Restricts the filter to one concrete resource.
    #[must_use]
    pub fn with_resource(mut self, resource: EntityRef) -> Self {
        self.resource = Some(resource);
        self
    }

    /// Restricts the filter to one stored relation.
    pub fn with_relation(mut self, relation: impl Into<String>) -> Result<Self, InputError> {
        self.relation = Some(Name::new(relation.into())?);
        Ok(self)
    }

    /// Restricts the filter to one subject or subject set.
    #[must_use]
    pub fn with_subject(mut self, subject: EntityRef) -> Self {
        self.subject = Some(subject);
        self
    }

    /// Returns the tenant boundary.
    #[must_use]
    pub const fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    /// Returns the optional exact resource.
    #[must_use]
    pub const fn resource(&self) -> Option<&EntityRef> {
        self.resource.as_ref()
    }

    /// Returns the optional exact relation.
    #[must_use]
    pub const fn relation(&self) -> Option<&Name> {
        self.relation.as_ref()
    }

    /// Returns the optional exact subject.
    #[must_use]
    pub const fn subject(&self) -> Option<&EntityRef> {
        self.subject.as_ref()
    }

    /// Returns whether one tuple satisfies every supplied field.
    #[must_use]
    pub fn matches(&self, tuple: &RelationshipTuple) -> bool {
        tuple.tenant() == &self.tenant
            && self
                .resource
                .as_ref()
                .is_none_or(|resource| tuple.resource() == resource)
            && self
                .relation
                .as_ref()
                .is_none_or(|relation| tuple.relation() == relation)
            && self
                .subject
                .as_ref()
                .is_none_or(|subject| tuple.subject() == subject)
    }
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
        if resource.is_wildcard() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a tuple resource cannot be a wildcard",
            ));
        }
        if subject.is_wildcard() && subject.relation.is_some() {
            return Err(InputError::new(
                InputErrorKind::InvalidResource,
                "a wildcard subject cannot be a subject set",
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
            InputError::new(
                InputErrorKind::InvalidRevision,
                "revision must start with `r`",
            )
        })?;
        let revision = number.parse::<u64>().map_err(|_| {
            InputError::new(
                InputErrorKind::InvalidRevision,
                "revision must contain an unsigned integer after `r`",
            )
        })?;
        Ok(Self(revision))
    }
}

/// Exact authorization state: one immutable model and relationship snapshot.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AuthorizationRevision {
    model: ModelId,
    relationships: Revision,
}

impl AuthorizationRevision {
    /// Creates an exact authorization revision.
    #[must_use]
    pub const fn new(model: ModelId, relationships: Revision) -> Self {
        Self {
            model,
            relationships,
        }
    }

    /// Returns the immutable model identity.
    #[must_use]
    pub const fn model(self) -> ModelId {
        self.model
    }

    /// Returns the relationship snapshot identity.
    #[must_use]
    pub const fn relationships(self) -> Revision {
        self.relationships
    }
}

impl Display for AuthorizationRevision {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.model, self.relationships)
    }
}

impl FromStr for AuthorizationRevision {
    type Err = InputError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (model, relationships) = value.split_once(':').ok_or_else(|| {
            InputError::new(
                InputErrorKind::InvalidRevision,
                "authorization revision must contain `:`",
            )
        })?;
        Ok(Self::new(model.parse()?, relationships.parse()?))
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
