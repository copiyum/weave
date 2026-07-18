use std::error::Error;

use weave_core::{
    CheckRequest, EntityRef, EvaluationLimits, Evaluator, Mutation, Outcome, RelationshipTuple,
    TenantId, compile_model,
};
use weave_memory::MemoryStore;

const MODEL: &str = r#"
model properties_v1
type user
type document {
  relation viewer: user
  relation editor: user
  permission view = viewer | editor
}
"#;

fn user(id: &str) -> Result<EntityRef, Box<dyn Error>> {
    Ok(EntityRef::new("user", id)?)
}

fn document(id: &str) -> Result<EntityRef, Box<dyn Error>> {
    Ok(EntityRef::new("document", id)?)
}

fn tuple(
    tenant: &TenantId,
    document_id: &str,
    relation: &str,
    user_id: &str,
) -> Result<RelationshipTuple, Box<dyn Error>> {
    Ok(RelationshipTuple::new(
        tenant.clone(),
        document(document_id)?,
        relation,
        user(user_id)?,
    )?)
}

#[test]
fn mutation_order_and_duplicates_do_not_change_decisions() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("property_tenant")?;

    // Exhaust every subset of a small relationship universe. This is a
    // deterministic property test: failures reproduce without a random seed.
    for mask in 0_u8..16 {
        let universe = [
            tuple(&tenant, "alpha", "viewer", "alice")?,
            tuple(&tenant, "alpha", "editor", "bob")?,
            tuple(&tenant, "beta", "viewer", "bob")?,
            tuple(&tenant, "beta", "editor", "alice")?,
        ];
        let selected: Vec<_> = universe
            .iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
            .map(|(_, relationship)| Mutation::Touch(relationship.clone()))
            .collect();
        let mut reversed_with_duplicates = selected.clone();
        reversed_with_duplicates.reverse();
        reversed_with_duplicates.extend(selected.clone());

        let first = MemoryStore::new();
        let second = MemoryStore::new();
        let first_revision = first.write(&model, &selected)?;
        let second_revision = second.write(&model, &reversed_with_duplicates)?;
        let first_evaluator = Evaluator::new(&model, &first, EvaluationLimits::default());
        let second_evaluator = Evaluator::new(&model, &second, EvaluationLimits::default());

        for user_id in ["alice", "bob"] {
            for document_id in ["alpha", "beta"] {
                let request = CheckRequest::new(
                    tenant.clone(),
                    user(user_id)?,
                    "view",
                    document(document_id)?,
                )?;
                assert_eq!(
                    first_evaluator.check(&request, first_revision)?.outcome(),
                    second_evaluator.check(&request, second_revision)?.outcome(),
                    "mask={mask}, user={user_id}, document={document_id}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn snapshots_are_immutable_across_all_write_sequences() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("property_tenant")?;
    let request = CheckRequest::new(tenant.clone(), user("alice")?, "view", document("report")?)?;

    for relation in ["viewer", "editor"] {
        let store = MemoryStore::new();
        let relationship = tuple(&tenant, "report", relation, "alice")?;
        let allow_revision = store.write(&model, &[Mutation::Touch(relationship.clone())])?;
        let deny_revision = store.write(&model, &[Mutation::Delete(relationship)])?;
        let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());

        assert_eq!(
            evaluator.check(&request, allow_revision)?.outcome(),
            Outcome::Allow
        );
        assert_eq!(
            evaluator.check(&request, deny_revision)?.outcome(),
            Outcome::Deny
        );
        assert_eq!(
            evaluator.check(&request, allow_revision)?,
            evaluator.check(&request, allow_revision)?,
            "same-revision evaluation must be deterministic"
        );
    }
    Ok(())
}
