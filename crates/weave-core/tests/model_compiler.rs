use std::error::Error;

use weave_core::{AuthorizationRevision, IrExpression, ModelErrorKind, Revision, compile_model};

const MODEL: &str = r#"
model workspace_v1

type user

type group {
  relation member: user | group#member
}

type folder {
  relation parent: folder
  relation viewer: user | group#member
  relation editor: user | group#member

  permission view = viewer | editor | parent->view
  permission edit = editor | parent->edit
}

type document {
  relation parent: folder
  relation viewer: user | group#member
  relation blocked: user

  permission view = (viewer | parent->view) - blocked
}
"#;

#[test]
fn compiles_relations_subject_sets_and_traversal() -> Result<(), Box<dyn Error>> {
    let ir = compile_model(MODEL)?;
    let document = ir
        .types()
        .iter()
        .find_map(|(name, entity_type)| (name.as_str() == "document").then_some(entity_type))
        .ok_or("document type missing")?;
    let view = document
        .permissions()
        .iter()
        .find_map(|(name, expression)| (name.as_str() == "view").then_some(expression))
        .ok_or("view permission missing")?;

    assert!(matches!(view, IrExpression::Exclusion(_, _)));
    assert!(ir.canonical_text().contains("parent->view"));
    Ok(())
}

#[test]
fn canonicalizes_commutative_expressions() -> Result<(), Box<dyn Error>> {
    let first = compile_model(
        "model example\ntype user\ntype doc { relation a: user relation b: user permission view = a | b }",
    )?;
    let second = compile_model(
        "model example\ntype user\ntype doc { relation b: user relation a: user permission view = b | a }",
    )?;

    assert_eq!(first.canonical_text(), second.canonical_text());
    Ok(())
}

#[test]
fn model_and_authorization_ids_are_stable_and_parseable() -> Result<(), Box<dyn Error>> {
    let first = compile_model(MODEL)?;
    let second = compile_model(MODEL)?;
    assert_eq!(first.id(), second.id());

    let changed = compile_model(&MODEL.replace("workspace_v1", "workspace_v2"))?;
    assert_ne!(first.id(), changed.id());

    let revision = AuthorizationRevision::new(first.id(), Revision::from_u64(42));
    assert_eq!(
        revision.to_string().parse::<AuthorizationRevision>()?,
        revision
    );
    Ok(())
}

#[test]
fn rejects_unknown_subject_set_relation() -> Result<(), Box<dyn Error>> {
    let error = compile_model(
        "model example\ntype user\ntype group { relation member: user }\ntype doc { relation viewer: group#missing }",
    )
    .err()
    .ok_or("model unexpectedly compiled")?;

    assert_eq!(error.kind(), ModelErrorKind::UnknownRelation);
    Ok(())
}

#[test]
fn rejects_ambiguous_names() -> Result<(), Box<dyn Error>> {
    let error = compile_model(
        "model example\ntype user\ntype doc { relation view: user permission view = view }",
    )
    .err()
    .ok_or("model unexpectedly compiled")?;

    assert_eq!(error.kind(), ModelErrorKind::AmbiguousReference);
    Ok(())
}

#[test]
fn reports_source_location_for_syntax_errors() -> Result<(), Box<dyn Error>> {
    let error = compile_model("model example\ntype doc { relation viewer user }")
        .err()
        .ok_or("model unexpectedly compiled")?;

    assert_eq!(error.kind(), ModelErrorKind::Syntax);
    assert_eq!(error.line(), 2);
    assert!(error.column() > 0);
    Ok(())
}

#[test]
fn rejects_recursive_exclusion() -> Result<(), Box<dyn Error>> {
    let error = compile_model(
        "model example\ntype user\ntype doc { relation viewer: user permission view = viewer - view }",
    )
    .err()
    .ok_or("non-stratified model unexpectedly compiled")?;

    assert_eq!(error.kind(), ModelErrorKind::NonStratifiedRecursion);
    Ok(())
}

#[test]
fn compiles_the_shared_model_with_typed_context() -> Result<(), Box<dyn Error>> {
    let source = include_str!("../../../tests/corpus/workspace.model");
    let ir = compile_model(source)?;

    assert!(ir.contexts().keys().any(|name| name.as_str() == "request"));
    assert!(
        ir.conditions()
            .keys()
            .any(|name| name.as_str() == "trusted_request")
    );
    assert!(
        ir.canonical_text()
            .contains("permission export = view & trusted_request(request)")
    );
    Ok(())
}

#[test]
fn rejects_non_boolean_context_fields() -> Result<(), Box<dyn Error>> {
    let error = compile_model(
        "model example context request { device: string } condition trusted(request: request) = request.device == true type user",
    )
    .err()
    .ok_or("invalid condition unexpectedly compiled")?;

    assert_eq!(error.kind(), ModelErrorKind::InvalidCondition);
    Ok(())
}

#[test]
fn rejects_models_above_the_source_limit() -> Result<(), Box<dyn Error>> {
    let source = "x".repeat(weave_core::MAX_MODEL_SOURCE_BYTES + 1);
    let error = compile_model(&source)
        .err()
        .ok_or("oversized model unexpectedly compiled")?;
    assert_eq!(error.kind(), ModelErrorKind::ModelTooLarge);
    Ok(())
}
