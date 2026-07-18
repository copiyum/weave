use std::error::Error;

use weave_core::{
    CheckRequest, ContextValue, EntityRef, EvaluationErrorKind, EvaluationLimits, Evaluator,
    InputErrorKind, ListObjectsRequest, Mutation, Outcome, RelationshipTuple, RequestContext,
    TenantId, compile_model,
};
use weave_memory::MemoryStore;

const MODEL: &str = r#"
model workspace_v1
context request { device_trusted: bool }
condition trusted_request(request: request) = request.device_trusted == true
type user
type group { relation member: user | group#member }
type folder {
  relation parent: folder
  relation viewer: user | group#member
  relation editor: user | group#member
  permission view = viewer | editor | parent->view
}
type document {
  relation parent: folder
  relation viewer: user | group#member
  relation blocked: user
  permission view = (viewer | parent->view) - blocked
  permission export = view & trusted_request(request)
}
"#;

fn entity(kind: &str, id: &str) -> Result<EntityRef, Box<dyn Error>> {
    Ok(EntityRef::new(kind, id)?)
}

fn subject_set(kind: &str, id: &str, relation: &str) -> Result<EntityRef, Box<dyn Error>> {
    Ok(EntityRef::subject_set(kind, id, relation)?)
}

fn tuple(
    tenant: &TenantId,
    resource_type: &str,
    resource_id: &str,
    relation: &str,
    subject: EntityRef,
) -> Result<RelationshipTuple, Box<dyn Error>> {
    Ok(RelationshipTuple::new(
        tenant.clone(),
        entity(resource_type, resource_id)?,
        relation,
        subject,
    )?)
}

#[test]
fn evaluates_nested_subject_sets_traversal_exclusion_and_batch() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = MemoryStore::new();
    let mutations = vec![
        Mutation::Touch(tuple(&tenant, "group", "eng", "member", alice.clone())?),
        Mutation::Touch(tuple(
            &tenant,
            "folder",
            "eng_docs",
            "viewer",
            subject_set("group", "eng", "member")?,
        )?),
        Mutation::Touch(tuple(
            &tenant,
            "document",
            "report",
            "parent",
            entity("folder", "eng_docs")?,
        )?),
        Mutation::Touch(tuple(
            &tenant,
            "document",
            "secret",
            "viewer",
            alice.clone(),
        )?),
        Mutation::Touch(tuple(
            &tenant,
            "document",
            "secret",
            "blocked",
            alice.clone(),
        )?),
    ];
    let revision = store.write(&model, &mutations)?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());

    let report = CheckRequest::new(
        tenant.clone(),
        alice.clone(),
        "view",
        entity("document", "report")?,
    )?;
    let secret = CheckRequest::new(tenant, alice, "view", entity("document", "secret")?)?;
    let explanation = evaluator.explain(&report, revision)?;
    let decisions = evaluator.batch_check(&[report, secret], revision)?;

    assert_eq!(explanation.witness().len(), 3);
    assert_eq!(decisions[0].outcome(), Outcome::Allow);
    assert_eq!(decisions[0].witness().len(), 3);
    assert_eq!(decisions[1].outcome(), Outcome::Deny);
    Ok(())
}

#[test]
fn list_cursor_remains_on_its_original_snapshot() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = MemoryStore::new();
    let first = tuple(&tenant, "document", "a", "viewer", alice.clone())?;
    let second = tuple(&tenant, "document", "b", "viewer", alice.clone())?;
    let revision = store.write(
        &model,
        &[Mutation::Touch(first.clone()), Mutation::Touch(second)],
    )?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let request =
        ListObjectsRequest::new(tenant.clone(), alice.clone(), "view", "document", 1, None)?;
    let first_page = evaluator.list_objects(&request, revision)?;
    let cursor = first_page
        .next_cursor()
        .cloned()
        .ok_or("expected another page")?;

    let mismatched = ListObjectsRequest::new(
        tenant.clone(),
        entity("user", "bob")?,
        "view",
        "document",
        1,
        Some(cursor.clone()),
    )?;
    let cursor_error = evaluator
        .list_objects(&mismatched, revision)
        .err()
        .ok_or("cursor unexpectedly accepted a different query")?;
    assert_eq!(cursor_error.kind(), EvaluationErrorKind::InvalidRequest);

    store.write(&model, &[Mutation::Delete(first)])?;

    let next_request = ListObjectsRequest::new(tenant, alice, "view", "document", 1, Some(cursor))?;
    let second_page = evaluator.list_objects(&next_request, revision)?;

    assert_eq!(first_page.objects()[0].id(), "a");
    assert_eq!(second_page.objects()[0].id(), "b");
    assert_eq!(second_page.revision(), revision);
    Ok(())
}

#[test]
fn recursive_subject_sets_terminate_without_a_grant() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let store = MemoryStore::new();
    let mutations = [
        Mutation::Touch(tuple(
            &tenant,
            "group",
            "a",
            "member",
            subject_set("group", "b", "member")?,
        )?),
        Mutation::Touch(tuple(
            &tenant,
            "group",
            "b",
            "member",
            subject_set("group", "a", "member")?,
        )?),
        Mutation::Touch(tuple(
            &tenant,
            "document",
            "report",
            "viewer",
            subject_set("group", "a", "member")?,
        )?),
    ];
    let revision = store.write(&model, &mutations)?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let request = CheckRequest::new(
        tenant,
        entity("user", "alice")?,
        "view",
        entity("document", "report")?,
    )?;

    let decision = evaluator.check(&request, revision)?;
    assert_eq!(decision.outcome(), Outcome::Deny);
    assert!(decision.cost().work < 20);
    Ok(())
}

#[test]
fn zero_witness_budget_truncates_without_changing_the_decision() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = MemoryStore::new();
    let relationship = tuple(&tenant, "document", "report", "viewer", alice.clone())?;
    let revision = store.write(&model, &[Mutation::Touch(relationship)])?;
    let limits = EvaluationLimits {
        max_witness_tuples: 0,
        ..EvaluationLimits::default()
    };
    let evaluator = Evaluator::new(&model, &store, limits);
    let request = CheckRequest::new(tenant, alice, "view", entity("document", "report")?)?;

    let decision = evaluator.check(&request, revision)?;
    assert_eq!(decision.outcome(), Outcome::Allow);
    assert!(decision.witness().is_empty());
    assert!(decision.witness_truncated());
    Ok(())
}

#[test]
fn invalid_mutation_batch_is_atomic() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let valid = tuple(&tenant, "document", "report", "viewer", alice.clone())?;
    let invalid = tuple(
        &tenant,
        "document",
        "report",
        "viewer",
        entity("group", "eng")?,
    )?;
    let store = MemoryStore::new();

    let error = store
        .write(&model, &[Mutation::Touch(valid), Mutation::Touch(invalid)])
        .err()
        .ok_or("invalid batch unexpectedly succeeded")?;
    let input = match error {
        weave_memory::MemoryError::InvalidTuple(input) => input,
        other => return Err(format!("unexpected store error: {other}").into()),
    };
    assert_eq!(input.kind(), InputErrorKind::InvalidSubjectType);

    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let request = CheckRequest::new(tenant, alice, "view", entity("document", "report")?)?;
    assert_eq!(evaluator.check_latest(&request)?.outcome(), Outcome::Deny);
    Ok(())
}

#[test]
fn conditions_allow_deny_and_fail_closed_on_missing_context() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = MemoryStore::new();
    let relationship = tuple(&tenant, "document", "report", "viewer", alice.clone())?;
    let revision = store.write(&model, &[Mutation::Touch(relationship)])?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());

    let base = CheckRequest::new(tenant, alice, "export", entity("document", "report")?)?;
    assert_eq!(
        evaluator.check(&base, revision)?.outcome(),
        Outcome::Indeterminate
    );

    let mut denied_context = RequestContext::new();
    denied_context.insert("device_trusted", ContextValue::Bool(false))?;
    assert_eq!(
        evaluator
            .check(&base.clone().with_context(denied_context), revision)?
            .outcome(),
        Outcome::Deny
    );

    let mut allowed_context = RequestContext::new();
    allowed_context.insert("device_trusted", ContextValue::Bool(true))?;
    let allowed = evaluator.check(&base.with_context(allowed_context), revision)?;
    assert_eq!(allowed.outcome(), Outcome::Allow);
    assert_eq!(allowed.cost().condition_fuel, 1);
    Ok(())
}
