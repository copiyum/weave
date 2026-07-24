use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Formatter};

use crate::domain::{ModelId, RelationshipTuple};
use crate::error::{InputError, InputErrorKind};
use crate::error::{ModelError, ModelErrorKind};
use crate::parser::{
    ParsedCondition, ParsedContext, ParsedContextField, ParsedExpression, ParsedModel,
    ParsedPermission, ParsedRelation, ParsedSubjectType, ParsedType,
};

/// A validated model identifier.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Name(String);

impl Name {
    /// Creates a validated model identifier.
    pub fn new(value: impl Into<String>) -> Result<Self, InputError> {
        let value = value.into();
        if valid_name(&value) {
            Ok(Self(value))
        } else {
            Err(InputError::new(
                InputErrorKind::InvalidName,
                format!("invalid name `{value}`; expected [a-z][a-z0-9_]{{0,63}}"),
            ))
        }
    }

    fn parse(value: String) -> Result<Self, ModelError> {
        if valid_name(&value) {
            Ok(Self(value))
        } else {
            Err(ModelError::semantic(
                ModelErrorKind::InvalidName,
                format!("invalid name `{value}`; expected [a-z][a-z0-9_]{{0,63}}"),
            ))
        }
    }

    /// Returns the identifier as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for Name {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A subject shape allowed by a stored relation.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SubjectType {
    kind: Name,
    relation: Option<Name>,
}

impl SubjectType {
    /// Returns the entity type accepted by this subject shape.
    #[must_use]
    pub const fn kind(&self) -> &Name {
        &self.kind
    }

    /// Returns the subject-set relation, when this shape is a userset.
    #[must_use]
    pub const fn relation(&self) -> Option<&Name> {
        self.relation.as_ref()
    }
}

/// A validated stored relation in AuthIR.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Relation {
    name: Name,
    subjects: Vec<SubjectType>,
}

/// Boolean request context declaration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextSchema {
    fields: BTreeSet<Name>,
}

impl ContextSchema {
    /// Returns fields in canonical name order.
    #[must_use]
    pub const fn fields(&self) -> &BTreeSet<Name> {
        &self.fields
    }
}

/// MVP condition lowered to one deterministic boolean equality check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Condition {
    context: Name,
    field: Name,
    expected: bool,
}

impl Condition {
    /// Returns the context declaration consumed by this condition.
    #[must_use]
    pub const fn context(&self) -> &Name {
        &self.context
    }

    /// Returns the boolean field read by this condition.
    #[must_use]
    pub const fn field(&self) -> &Name {
        &self.field
    }

    /// Returns the boolean value required for the condition to match.
    #[must_use]
    pub const fn expected(&self) -> bool {
        self.expected
    }
}

impl Relation {
    /// Returns the relation name.
    #[must_use]
    pub const fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the sorted, unique subject shapes accepted by the relation.
    #[must_use]
    pub fn subjects(&self) -> &[SubjectType] {
        &self.subjects
    }
}

/// A resolved set expression in canonical AuthIR.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum IrExpression {
    /// Read a stored relation on the current resource.
    Relation(Name),
    /// Evaluate another permission on the current resource.
    Permission(Name),
    /// Evaluate one boolean request-context condition.
    Condition { name: Name, context: Name },
    /// Follow a relation and evaluate a relation on each target.
    TraverseRelation { relation: Name, target: Name },
    /// Follow a relation and evaluate a permission on each target.
    TraversePermission { relation: Name, target: Name },
    /// Set union. Children are flattened, sorted, and deduplicated.
    Union(Vec<Self>),
    /// Set intersection. Children are flattened, sorted, and deduplicated.
    Intersection(Vec<Self>),
    /// Set difference.
    Exclusion(Box<Self>, Box<Self>),
}

/// One entity type in canonical AuthIR.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EntityType {
    relations: BTreeMap<Name, Relation>,
    permissions: BTreeMap<Name, IrExpression>,
}

impl EntityType {
    /// Returns this type's relations in canonical name order.
    #[must_use]
    pub const fn relations(&self) -> &BTreeMap<Name, Relation> {
        &self.relations
    }

    /// Returns this type's permissions in canonical name order.
    #[must_use]
    pub const fn permissions(&self) -> &BTreeMap<Name, IrExpression> {
        &self.permissions
    }
}

/// Canonical, typed authorization intermediate representation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthIr {
    version: u32,
    id: ModelId,
    name: Name,
    contexts: BTreeMap<Name, ContextSchema>,
    conditions: BTreeMap<Name, Condition>,
    types: BTreeMap<Name, EntityType>,
}

/// Bounded compatibility result for a candidate model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelCompatibilityReport {
    /// Number of distinct tuple shapes checked.
    pub checked_shapes: u64,
    /// Number of live tuples represented by those shapes.
    pub checked_tuples: u64,
    /// Number of live tuples incompatible with the candidate.
    pub incompatible_tuples: u64,
    /// Bounded structural examples.
    pub samples: Vec<String>,
}

impl AuthIr {
    /// Returns the authorization model language version.
    #[must_use]
    pub const fn language_version(&self) -> u32 {
        self.version
    }

    /// Returns the stable identity of this canonical model.
    #[must_use]
    pub const fn id(&self) -> ModelId {
        self.id
    }
    /// Returns the model name.
    #[must_use]
    pub const fn name(&self) -> &Name {
        &self.name
    }

    /// Returns entity types in deterministic name order.
    #[must_use]
    pub const fn types(&self) -> &BTreeMap<Name, EntityType> {
        &self.types
    }

    /// Returns request context schemas in canonical name order.
    #[must_use]
    pub const fn contexts(&self) -> &BTreeMap<Name, ContextSchema> {
        &self.contexts
    }

    /// Returns condition programs in canonical name order.
    #[must_use]
    pub const fn conditions(&self) -> &BTreeMap<Name, Condition> {
        &self.conditions
    }

    /// Produces a deterministic representation suitable for fixtures and hashing.
    #[must_use]
    pub fn canonical_text(&self) -> String {
        let mut output = format!("schema v{}\nmodel {}\n", self.version, self.name);
        for (context_name, context) in &self.contexts {
            output.push_str(&format!("context {context_name} {{\n"));
            for field_name in &context.fields {
                output.push_str(&format!("  {field_name}: bool\n"));
            }
            output.push_str("}\n");
        }
        for (condition_name, condition) in &self.conditions {
            output.push_str(&format!(
                "condition {condition_name}({}: {}) = {}.{} == {}\n",
                condition.context,
                condition.context,
                condition.context,
                condition.field,
                condition.expected
            ));
        }
        for (type_name, entity_type) in &self.types {
            output.push_str(&format!("type {type_name} {{\n"));
            for relation in entity_type.relations.values() {
                let subjects = relation
                    .subjects
                    .iter()
                    .map(format_subject_type)
                    .collect::<Vec<_>>()
                    .join(" | ");
                output.push_str(&format!("  relation {}: {subjects}\n", relation.name));
            }
            for (permission, expression) in &entity_type.permissions {
                output.push_str(&format!(
                    "  permission {permission} = {}\n",
                    format_expression(expression)
                ));
            }
            output.push_str("}\n");
        }
        output
    }

    /// Validates that a relationship tuple conforms to this model.
    pub fn validate_tuple(&self, tuple: &RelationshipTuple) -> Result<(), InputError> {
        self.validate_tuple_shape(
            tuple.resource().kind(),
            tuple.relation(),
            tuple.subject().kind(),
            tuple.subject().relation(),
        )
    }

    /// Validates the structural fields shared by one or more relationship tuples.
    pub fn validate_tuple_shape(
        &self,
        resource_kind: &Name,
        relation_name: &Name,
        subject_kind: &Name,
        subject_relation: Option<&Name>,
    ) -> Result<(), InputError> {
        let entity_type = self.types.get(resource_kind).ok_or_else(|| {
            InputError::new(
                InputErrorKind::UnknownType,
                format!("unknown resource type `{resource_kind}`"),
            )
        })?;
        let relation = entity_type.relations.get(relation_name).ok_or_else(|| {
            InputError::new(
                InputErrorKind::UnknownRelation,
                format!("unknown relation `{resource_kind}.{relation_name}`"),
            )
        })?;

        let allowed = relation.subjects.iter().any(|subject_type| {
            subject_type.kind == *subject_kind && subject_type.relation.as_ref() == subject_relation
        });
        if allowed {
            Ok(())
        } else {
            Err(InputError::new(
                InputErrorKind::InvalidSubjectType,
                format!(
                    "subject shape `{subject_kind}{}` is not allowed by \
                     `{resource_kind}.{relation_name}`",
                    subject_relation.map_or_else(String::new, |name| format!("#{name}"))
                ),
            ))
        }
    }
}

fn valid_name(value: &str) -> bool {
    let valid_length = !value.is_empty() && value.len() <= 64;
    let mut characters = value.chars();
    let valid_start = characters
        .next()
        .is_some_and(|character| character.is_ascii_lowercase());
    let valid_rest = characters.all(|character| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
    });
    valid_length && valid_start && valid_rest
}

/// Parses, type-checks, and canonicalizes one authorization model.
pub fn compile_model(source: &str) -> Result<AuthIr, ModelError> {
    if source.len() > crate::MAX_MODEL_SOURCE_BYTES {
        return Err(ModelError::semantic(
            ModelErrorKind::ModelTooLarge,
            format!(
                "model source exceeds {} bytes",
                crate::MAX_MODEL_SOURCE_BYTES
            ),
        ));
    }
    compile(crate::parser::parse(source)?)
}

fn compile(parsed: ParsedModel) -> Result<AuthIr, ModelError> {
    let ParsedModel {
        version,
        name,
        contexts,
        conditions,
        types: parsed_types,
    } = parsed;
    let model_name = Name::parse(name)?;
    let contexts = collect_contexts(contexts)?;
    let conditions = collect_conditions(conditions, &contexts)?;
    let raw_types = collect_types(parsed_types)?;
    let definition_count = raw_types
        .values()
        .map(|entity_type| entity_type.relations.len() + entity_type.permissions.len())
        .sum::<usize>();
    if raw_types.len() > 256 || definition_count > 4_096 {
        return Err(ModelError::semantic(
            ModelErrorKind::ModelTooLarge,
            "model exceeds 256 types or 4096 relation and permission definitions",
        ));
    }
    validate_subject_types(&raw_types)?;

    let mut types = BTreeMap::new();
    for (type_name, raw_type) in &raw_types {
        let mut relations = BTreeMap::new();
        for (relation_name, subjects) in &raw_type.relations {
            relations.insert(
                relation_name.clone(),
                Relation {
                    name: relation_name.clone(),
                    subjects: subjects.clone(),
                },
            );
        }

        let mut permissions = BTreeMap::new();
        for (permission_name, expression) in &raw_type.permissions {
            let resolved = resolve_expression(expression, type_name, &raw_types, &conditions)?;
            permissions.insert(permission_name.clone(), resolved);
        }

        types.insert(
            type_name.clone(),
            EntityType {
                relations,
                permissions,
            },
        );
    }

    validate_stratification(&types)?;

    let mut model = AuthIr {
        version,
        id: ModelId::from_bytes([0; 32]),
        name: model_name,
        contexts,
        conditions,
        types,
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"weave-authorization-model\0");
    hasher.update(model.canonical_text().as_bytes());
    model.id = ModelId::from_bytes(*hasher.finalize().as_bytes());
    Ok(model)
}

fn collect_contexts(
    parsed_contexts: Vec<ParsedContext>,
) -> Result<BTreeMap<Name, ContextSchema>, ModelError> {
    let mut contexts = BTreeMap::new();
    for parsed in parsed_contexts {
        let name = Name::parse(parsed.name)?;
        if contexts.contains_key(&name) {
            return Err(duplicate("context", &name));
        }
        let mut fields = BTreeSet::new();
        for field in parsed.fields {
            let field_name = compile_context_field(field)?;
            if !fields.insert(field_name.clone()) {
                return Err(duplicate("context field", &field_name));
            }
        }
        contexts.insert(name, ContextSchema { fields });
    }
    Ok(contexts)
}

fn compile_context_field(parsed: ParsedContextField) -> Result<Name, ModelError> {
    let name = Name::parse(parsed.name)?;
    if parsed.kind != "bool" {
        return Err(ModelError::semantic(
            ModelErrorKind::InvalidCondition,
            format!(
                "unsupported context field type `{}`; expected `bool`",
                parsed.kind
            ),
        ));
    }
    Ok(name)
}

fn collect_conditions(
    parsed_conditions: Vec<ParsedCondition>,
    contexts: &BTreeMap<Name, ContextSchema>,
) -> Result<BTreeMap<Name, Condition>, ModelError> {
    let mut conditions = BTreeMap::new();
    for parsed in parsed_conditions {
        let name = Name::parse(parsed.name)?;
        if conditions.contains_key(&name) {
            return Err(duplicate("condition", &name));
        }
        let context = Name::parse(parsed.context)?;
        let field = Name::parse(parsed.field)?;
        let schema = contexts.get(&context).ok_or_else(|| {
            ModelError::semantic(
                ModelErrorKind::UnknownCondition,
                format!("condition `{name}` references unknown context `{context}`"),
            )
        })?;
        if !schema.fields.contains(&field) {
            return Err(ModelError::semantic(
                ModelErrorKind::UnknownCondition,
                format!("condition `{name}` references unknown field `{context}.{field}`"),
            ));
        }
        conditions.insert(
            name,
            Condition {
                context,
                field,
                expected: parsed.expected,
            },
        );
    }
    Ok(conditions)
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct PermissionNode {
    entity_type: Name,
    permission: Name,
}

#[derive(Clone, Debug)]
struct DependencyEdge {
    target: PermissionNode,
    negative: bool,
}

fn validate_stratification(types: &BTreeMap<Name, EntityType>) -> Result<(), ModelError> {
    let mut graph: BTreeMap<PermissionNode, Vec<DependencyEdge>> = BTreeMap::new();
    for (type_name, entity_type) in types {
        for (permission_name, expression) in &entity_type.permissions {
            let source = PermissionNode {
                entity_type: type_name.clone(),
                permission: permission_name.clone(),
            };
            let mut edges = Vec::new();
            collect_dependencies(expression, type_name, types, false, &mut edges);
            graph.insert(source, edges);
        }
    }

    for (source, edges) in &graph {
        for edge in edges.iter().filter(|edge| edge.negative) {
            if edge.target == *source || reaches(&graph, &edge.target, source, &mut BTreeSet::new())
            {
                return Err(ModelError::semantic(
                    ModelErrorKind::NonStratifiedRecursion,
                    format!(
                        "permission `{}.{}` has recursive exclusion through `{}.{}`",
                        source.entity_type,
                        source.permission,
                        edge.target.entity_type,
                        edge.target.permission
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn collect_dependencies(
    expression: &IrExpression,
    current_type: &Name,
    types: &BTreeMap<Name, EntityType>,
    negative: bool,
    edges: &mut Vec<DependencyEdge>,
) {
    match expression {
        IrExpression::Permission(permission) => edges.push(DependencyEdge {
            target: PermissionNode {
                entity_type: current_type.clone(),
                permission: permission.clone(),
            },
            negative,
        }),
        IrExpression::TraversePermission { relation, target } => {
            if let Some(relation) = types[current_type].relations.get(relation) {
                edges.extend(relation.subjects.iter().map(|subject| DependencyEdge {
                    target: PermissionNode {
                        entity_type: subject.kind.clone(),
                        permission: target.clone(),
                    },
                    negative,
                }));
            }
        }
        IrExpression::Union(children) | IrExpression::Intersection(children) => {
            for child in children {
                collect_dependencies(child, current_type, types, negative, edges);
            }
        }
        IrExpression::Exclusion(base, subtract) => {
            collect_dependencies(base, current_type, types, negative, edges);
            collect_dependencies(subtract, current_type, types, true, edges);
        }
        IrExpression::Relation(_)
        | IrExpression::Condition { .. }
        | IrExpression::TraverseRelation { .. } => {}
    }
}

fn reaches(
    graph: &BTreeMap<PermissionNode, Vec<DependencyEdge>>,
    current: &PermissionNode,
    target: &PermissionNode,
    visited: &mut BTreeSet<PermissionNode>,
) -> bool {
    if current == target {
        return true;
    }
    if !visited.insert(current.clone()) {
        return false;
    }
    graph.get(current).is_some_and(|edges| {
        edges
            .iter()
            .any(|edge| reaches(graph, &edge.target, target, visited))
    })
}

struct RawType {
    relations: BTreeMap<Name, Vec<SubjectType>>,
    permissions: BTreeMap<Name, ParsedExpression>,
}

fn collect_types(types: Vec<ParsedType>) -> Result<BTreeMap<Name, RawType>, ModelError> {
    let mut collected = BTreeMap::new();
    for parsed_type in types {
        let type_name = Name::parse(parsed_type.name)?;
        if collected.contains_key(&type_name) {
            return Err(duplicate("type", &type_name));
        }
        let raw_type = collect_type(parsed_type.relations, parsed_type.permissions)?;
        collected.insert(type_name, raw_type);
    }
    Ok(collected)
}

fn collect_type(
    relations: Vec<ParsedRelation>,
    permissions: Vec<ParsedPermission>,
) -> Result<RawType, ModelError> {
    let mut relation_map = BTreeMap::new();
    for relation in relations {
        let relation_name = Name::parse(relation.name)?;
        if relation_map.contains_key(&relation_name) {
            return Err(duplicate("relation", &relation_name));
        }
        let mut subjects = relation
            .subjects
            .into_iter()
            .map(convert_subject_type)
            .collect::<Result<Vec<_>, _>>()?;
        subjects.sort();
        subjects.dedup();
        relation_map.insert(relation_name, subjects);
    }

    let mut permission_map = BTreeMap::new();
    for permission in permissions {
        let permission_name = Name::parse(permission.name)?;
        if permission_map.contains_key(&permission_name) {
            return Err(duplicate("permission", &permission_name));
        }
        if relation_map.contains_key(&permission_name) {
            return Err(ModelError::semantic(
                ModelErrorKind::AmbiguousReference,
                format!("`{permission_name}` cannot be both a relation and permission"),
            ));
        }
        permission_map.insert(permission_name, permission.expression);
    }

    Ok(RawType {
        relations: relation_map,
        permissions: permission_map,
    })
}

fn convert_subject_type(subject: ParsedSubjectType) -> Result<SubjectType, ModelError> {
    Ok(SubjectType {
        kind: Name::parse(subject.kind)?,
        relation: subject.relation.map(Name::parse).transpose()?,
    })
}

fn validate_subject_types(types: &BTreeMap<Name, RawType>) -> Result<(), ModelError> {
    for raw_type in types.values() {
        for subjects in raw_type.relations.values() {
            for subject in subjects {
                let target = types.get(&subject.kind).ok_or_else(|| {
                    ModelError::semantic(
                        ModelErrorKind::UnknownType,
                        format!("unknown subject type `{}`", subject.kind),
                    )
                })?;
                if let Some(relation) = &subject.relation {
                    if !target.relations.contains_key(relation) {
                        return Err(ModelError::semantic(
                            ModelErrorKind::UnknownRelation,
                            format!("unknown subject-set relation `{}#{relation}`", subject.kind),
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn resolve_expression(
    expression: &ParsedExpression,
    current_type: &Name,
    types: &BTreeMap<Name, RawType>,
    conditions: &BTreeMap<Name, Condition>,
) -> Result<IrExpression, ModelError> {
    let current = &types[current_type];
    match expression {
        ParsedExpression::Reference(reference) => {
            let reference = Name::parse(reference.clone())?;
            if current.relations.contains_key(&reference) {
                Ok(IrExpression::Relation(reference))
            } else if current.permissions.contains_key(&reference) {
                Ok(IrExpression::Permission(reference))
            } else {
                Err(ModelError::semantic(
                    ModelErrorKind::UnknownPermission,
                    format!("unknown relation or permission `{current_type}.{reference}`"),
                ))
            }
        }
        ParsedExpression::ConditionCall { name, argument } => {
            let name = Name::parse(name.clone())?;
            let argument = Name::parse(argument.clone())?;
            let condition = conditions.get(&name).ok_or_else(|| {
                ModelError::semantic(
                    ModelErrorKind::UnknownCondition,
                    format!("unknown condition `{name}`"),
                )
            })?;
            if argument != condition.context {
                return Err(ModelError::semantic(
                    ModelErrorKind::InvalidCondition,
                    format!(
                        "condition `{name}` expects context `{}`, received `{argument}`",
                        condition.context
                    ),
                ));
            }
            Ok(IrExpression::Condition {
                name,
                context: argument,
            })
        }
        ParsedExpression::Traverse { relation, target } => {
            resolve_traversal(relation, target, current_type, types)
        }
        ParsedExpression::Union(left, right) => Ok(canonical_union(vec![
            resolve_expression(left, current_type, types, conditions)?,
            resolve_expression(right, current_type, types, conditions)?,
        ])),
        ParsedExpression::Intersection(left, right) => Ok(canonical_intersection(vec![
            resolve_expression(left, current_type, types, conditions)?,
            resolve_expression(right, current_type, types, conditions)?,
        ])),
        ParsedExpression::Exclusion(left, right) => Ok(IrExpression::Exclusion(
            Box::new(resolve_expression(left, current_type, types, conditions)?),
            Box::new(resolve_expression(right, current_type, types, conditions)?),
        )),
    }
}

fn resolve_traversal(
    relation: &str,
    target: &str,
    current_type: &Name,
    types: &BTreeMap<Name, RawType>,
) -> Result<IrExpression, ModelError> {
    let relation = Name::parse(relation.to_owned())?;
    let target = Name::parse(target.to_owned())?;
    let subjects = types[current_type]
        .relations
        .get(&relation)
        .ok_or_else(|| {
            ModelError::semantic(
                ModelErrorKind::UnknownRelation,
                format!("unknown traversal relation `{current_type}.{relation}`"),
            )
        })?;

    let mut target_kinds = BTreeSet::new();
    for subject in subjects {
        if subject.relation.is_some() {
            return Err(ModelError::semantic(
                ModelErrorKind::InvalidTraversal,
                format!("cannot traverse subject-set relation `{current_type}.{relation}`"),
            ));
        }
        let target_type = &types[&subject.kind];
        if target_type.relations.contains_key(&target) {
            target_kinds.insert(TargetKind::Relation);
        } else if target_type.permissions.contains_key(&target) {
            target_kinds.insert(TargetKind::Permission);
        } else {
            return Err(ModelError::semantic(
                ModelErrorKind::InvalidTraversal,
                format!(
                    "traversal target `{}.{target}` does not exist",
                    subject.kind
                ),
            ));
        }
    }

    match (target_kinds.len(), target_kinds.iter().next().copied()) {
        (1, Some(TargetKind::Relation)) => Ok(IrExpression::TraverseRelation { relation, target }),
        (1, Some(TargetKind::Permission)) => {
            Ok(IrExpression::TraversePermission { relation, target })
        }
        _ => Err(ModelError::semantic(
            ModelErrorKind::InvalidTraversal,
            format!("traversal `{current_type}.{relation}->{target}` has mixed target kinds"),
        )),
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum TargetKind {
    Relation,
    Permission,
}

fn canonical_union(expressions: Vec<IrExpression>) -> IrExpression {
    canonical_set_expression(expressions, true)
}

fn canonical_intersection(expressions: Vec<IrExpression>) -> IrExpression {
    canonical_set_expression(expressions, false)
}

fn canonical_set_expression(expressions: Vec<IrExpression>, union: bool) -> IrExpression {
    let mut flattened = Vec::new();
    for expression in expressions {
        match expression {
            IrExpression::Union(children) if union => flattened.extend(children),
            IrExpression::Intersection(children) if !union => flattened.extend(children),
            other => flattened.push(other),
        }
    }
    flattened.sort();
    flattened.dedup();

    if flattened.len() == 1 {
        flattened.remove(0)
    } else if union {
        IrExpression::Union(flattened)
    } else {
        IrExpression::Intersection(flattened)
    }
}

fn duplicate(kind: &str, name: &Name) -> ModelError {
    ModelError::semantic(
        ModelErrorKind::DuplicateDefinition,
        format!("duplicate {kind} `{name}`"),
    )
}

fn format_subject_type(subject: &SubjectType) -> String {
    subject.relation.as_ref().map_or_else(
        || subject.kind.to_string(),
        |relation| format!("{}#{relation}", subject.kind),
    )
}

fn format_expression(expression: &IrExpression) -> String {
    match expression {
        IrExpression::Relation(name) | IrExpression::Permission(name) => name.to_string(),
        IrExpression::Condition { name, context } => format!("{name}({context})"),
        IrExpression::TraverseRelation { relation, target }
        | IrExpression::TraversePermission { relation, target } => {
            format!("{relation}->{target}")
        }
        IrExpression::Union(children) => children
            .iter()
            .map(format_expression)
            .collect::<Vec<_>>()
            .join(" | "),
        IrExpression::Intersection(children) => children
            .iter()
            .map(format_expression)
            .collect::<Vec<_>>()
            .join(" & "),
        IrExpression::Exclusion(base, subtract) => {
            format!(
                "({}) - ({})",
                format_expression(base),
                format_expression(subtract)
            )
        }
    }
}
