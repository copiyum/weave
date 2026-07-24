use std::error::Error;

use weave_core::{
    CheckRequest, EntityRef, EvaluationErrorKind, EvaluationLimits, Evaluator, InputErrorKind,
    ListObjectsRequest, ListSubjectsRequest, MemoryError, MemoryStore, Mutation, Outcome,
    RelationshipReader, RelationshipTuple, RequestContext, TenantId, compile_model,
};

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
    let store = MemoryStore::new(&model);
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
    let decisions = evaluator.batch_check(&[report, secret], revision)?;
    let report = decisions[0]
        .result()
        .as_ref()
        .map_err(|error| Box::new(error.clone()) as Box<dyn Error>)?;
    let secret = decisions[1]
        .result()
        .as_ref()
        .map_err(|error| Box::new(error.clone()) as Box<dyn Error>)?;

    assert_eq!(report.outcome(), Outcome::Allow);
    assert_eq!(report.witness().len(), 3);
    assert_eq!(secret.outcome(), Outcome::Deny);
    Ok(())
}

#[test]
fn list_cursor_remains_on_its_original_snapshot() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = MemoryStore::new(&model);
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
    let store = MemoryStore::new(&model);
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
    let store = MemoryStore::new(&model);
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
    let store = MemoryStore::new(&model);

    let error = store
        .write(&model, &[Mutation::Touch(valid), Mutation::Touch(invalid)])
        .err()
        .ok_or("invalid batch unexpectedly succeeded")?;
    let input = match error {
        MemoryError::InvalidTuple(input) => input,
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
    let store = MemoryStore::new(&model);
    let relationship = tuple(&tenant, "document", "report", "viewer", alice.clone())?;
    let revision = store.write(&model, &[Mutation::Touch(relationship)])?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());

    let base = CheckRequest::new(tenant, alice, "export", entity("document", "report")?)?;
    assert_eq!(
        evaluator.check(&base, revision)?.outcome(),
        Outcome::Indeterminate
    );

    let mut denied_context = RequestContext::new();
    denied_context.insert("device_trusted", false)?;
    assert_eq!(
        evaluator
            .check(&base.clone().with_context(denied_context), revision)?
            .outcome(),
        Outcome::Deny
    );

    let mut allowed_context = RequestContext::new();
    allowed_context.insert("device_trusted", true)?;
    let allowed = evaluator.check(&base.with_context(allowed_context), revision)?;
    assert_eq!(allowed.outcome(), Outcome::Allow);
    Ok(())
}

#[test]
fn list_rejects_permissions_without_an_indexable_relationship() -> Result<(), Box<dyn Error>> {
    let model = compile_model(
        r#"
model context_only_v1
context request { trusted: bool }
condition trusted(request: request) = request.trusted == true
type user
type document { permission view = trusted(request) }
"#,
    )?;
    let store = MemoryStore::new(&model);
    let mut context = RequestContext::new();
    context.insert("trusted", true)?;
    let request = ListObjectsRequest::new(
        TenantId::new("acme")?,
        entity("user", "alice")?,
        "view",
        "document",
        10,
        None,
    )?
    .with_context(context);
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let error = evaluator
        .list_objects(&request, evaluator.latest_revision()?)
        .err()
        .ok_or("context-only list unexpectedly scanned all objects")?;
    assert_eq!(error.kind(), EvaluationErrorKind::UnindexedList);
    Ok(())
}

#[test]
fn wildcard_subjects_and_exclusions_support_inverse_lookup() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let store = MemoryStore::new(&model);
    let document = entity("document", "public")?;
    let alice = entity("user", "alice")?;
    let bob = entity("user", "bob")?;
    let revision = store.write(
        &model,
        &[
            Mutation::Touch(tuple(
                &tenant,
                "document",
                "public",
                "viewer",
                EntityRef::wildcard("user")?,
            )?),
            Mutation::Touch(tuple(
                &tenant,
                "document",
                "public",
                "blocked",
                alice.clone(),
            )?),
        ],
    )?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    assert_eq!(
        evaluator
            .check(
                &CheckRequest::new(tenant.clone(), alice, "view", document.clone())?,
                revision,
            )?
            .outcome(),
        Outcome::Deny
    );
    assert_eq!(
        evaluator
            .check(
                &CheckRequest::new(tenant.clone(), bob, "view", document.clone())?,
                revision,
            )?
            .outcome(),
        Outcome::Allow
    );
    let page = evaluator.list_subjects(
        &ListSubjectsRequest::new(tenant, document, "view", "user", 10, None)?,
        revision,
    )?;
    assert!(page.wildcard());
    assert_eq!(page.subjects(), &[entity("user", "alice")?]);
    Ok(())
}

#[test]
fn contextual_tuples_are_bounded_ephemeral_and_indexed() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let document = entity("document", "draft")?;
    let store = MemoryStore::new(&model);
    let revision = store.latest_revision()?;
    let contextual = tuple(&tenant, "document", "draft", "viewer", alice.clone())?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let decision = evaluator.check(
        &CheckRequest::new(tenant.clone(), alice.clone(), "view", document)?
            .with_contextual_tuples(vec![contextual.clone()]),
        revision,
    )?;
    assert_eq!(decision.outcome(), Outcome::Allow);
    let page = evaluator.list_objects(
        &ListObjectsRequest::new(tenant, alice, "view", "document", 10, None)?
            .with_contextual_tuples(vec![contextual]),
        revision,
    )?;
    assert_eq!(page.objects(), &[entity("document", "draft")?]);
    assert_eq!(store.latest_revision()?, revision);
    Ok(())
}

#[test]
fn batch_returns_item_errors_with_correlation_ids() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = MemoryStore::new(&model);
    let revision = store.latest_revision()?;
    let good = CheckRequest::new(
        tenant.clone(),
        alice.clone(),
        "view",
        entity("document", "report")?,
    )?
    .with_correlation_id("good")?;
    let bad = CheckRequest::new(tenant, alice, "missing", entity("document", "report")?)?
        .with_correlation_id("bad")?;
    let results = Evaluator::new(&model, &store, EvaluationLimits::default())
        .batch_check(&[good, bad], revision)?;
    assert_eq!(results[0].correlation_id(), Some("good"));
    assert!(results[0].result().is_ok());
    assert_eq!(results[1].correlation_id(), Some("bad"));
    assert!(matches!(
        results[1].result(),
        Err(error) if error.kind() == EvaluationErrorKind::InvalidRequest
    ));
    Ok(())
}

#[test]
fn list_candidate_expansion_respects_the_work_budget() -> Result<(), Box<dyn Error>> {
    let model = compile_model(
        r#"
model bounded_list_v1
type user
type document {
  relation viewer: user
  permission view = viewer
}
"#,
    )?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = MemoryStore::new(&model);
    let mutations = (0..3)
        .map(|index| {
            tuple(
                &tenant,
                "document",
                &format!("doc-{index}"),
                "viewer",
                alice.clone(),
            )
            .map(Mutation::Touch)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let revision = store.write(&model, &mutations)?;
    let request = ListObjectsRequest::new(tenant, alice, "view", "document", 10, None)?;
    let limits = EvaluationLimits {
        max_work: 2,
        ..EvaluationLimits::default()
    };
    let error = Evaluator::new(&model, &store, limits)
        .list_objects(&request, revision)
        .err()
        .ok_or("candidate expansion unexpectedly ignored the work budget")?;
    assert_eq!(error.kind(), EvaluationErrorKind::BudgetExceeded);
    Ok(())
}
