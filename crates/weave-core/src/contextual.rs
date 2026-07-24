use std::collections::BTreeSet;

use crate::{
    AuthorizationRevision, EntityRef, EvaluationError, Name, RelationshipFilter,
    RelationshipSnapshot, RelationshipTuple, TenantId,
};

pub(crate) struct ContextualSnapshot<'a> {
    base: &'a dyn RelationshipSnapshot,
    tuples: &'a [RelationshipTuple],
}

impl<'a> ContextualSnapshot<'a> {
    pub(crate) const fn new(
        base: &'a dyn RelationshipSnapshot,
        tuples: &'a [RelationshipTuple],
    ) -> Self {
        Self { base, tuples }
    }
}

impl RelationshipSnapshot for ContextualSnapshot<'_> {
    fn revision(&self) -> AuthorizationRevision {
        self.base.revision()
    }

    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        let mut tuples = self.base.read_relation(tenant, resource, relation, limit)?;
        tuples.extend(
            self.tuples
                .iter()
                .filter(|tuple| {
                    tuple.tenant() == tenant
                        && tuple.resource() == resource
                        && tuple.relation() == relation
                })
                .cloned(),
        );
        tuples.sort();
        tuples.dedup();
        tuples.truncate(limit);
        Ok(tuples)
    }

    fn list_resources_by_subject(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        relations: &[Name],
        subject: &EntityRef,
        limit: usize,
    ) -> Result<Option<Vec<EntityRef>>, EvaluationError> {
        let Some(resources) = self.base.list_resources_by_subject(
            tenant,
            resource_type,
            relations,
            subject,
            limit,
        )?
        else {
            return Ok(None);
        };
        let mut resources = resources.into_iter().collect::<BTreeSet<_>>();
        resources.extend(
            self.tuples
                .iter()
                .filter(|tuple| {
                    tuple.tenant() == tenant
                        && tuple.resource().kind() == resource_type
                        && relations.contains(tuple.relation())
                        && tuple.subject().relation().is_none()
                        && (tuple.subject() == subject
                            || (tuple.subject().is_wildcard()
                                && tuple.subject().kind() == subject.kind()))
                })
                .map(|tuple| tuple.resource().clone()),
        );
        Ok(Some(resources.into_iter().take(limit).collect()))
    }

    fn read_relationships(
        &self,
        filter: &RelationshipFilter,
        after: Option<&RelationshipTuple>,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        let mut tuples = self.base.read_relationships(filter, after, limit)?;
        tuples.extend(
            self.tuples
                .iter()
                .filter(|tuple| filter.matches(tuple) && after.is_none_or(|cursor| *tuple > cursor))
                .cloned(),
        );
        tuples.sort();
        tuples.dedup();
        tuples.truncate(limit);
        Ok(tuples)
    }
}
