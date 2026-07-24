use std::error::Error;

use weave_core::{
    CheckRequest, EntityRef, EvaluationLimits, Evaluator, MemoryStore, Mutation, Outcome,
    RelationshipTuple, RequestContext, TenantId, compile_model, parse_model_assertions,
};

const MODEL: &str = include_str!("../../../tests/corpus/workspace.model");
const TUPLES: &str = include_str!("../../../tests/corpus/workspace.tuples");
const CHECKS: &str = include_str!("../../../tests/corpus/workspace.checks");

fn entity(value: &str) -> Result<EntityRef, Box<dyn Error>> {
    let (kind, remainder) = value.split_once(':').ok_or("entity is missing `:`")?;
    match remainder.split_once('#') {
        Some((id, relation)) => Ok(EntityRef::subject_set(kind, id, relation)?),
        None => Ok(EntityRef::new(kind, remainder)?),
    }
}

fn data_lines(value: &str) -> impl Iterator<Item = &str> {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

#[test]
fn shared_semantic_corpus_matches_rust_engine() -> Result<(), Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let store = MemoryStore::new(&model);
    let mutations = data_lines(TUPLES)
        .map(|line| -> Result<Mutation, Box<dyn Error>> {
            let fields: Vec<_> = line.split('|').collect();
            if fields.len() != 4 {
                return Err(format!("invalid tuple corpus line: {line}").into());
            }
            Ok(Mutation::Touch(RelationshipTuple::new(
                TenantId::new(fields[0])?,
                entity(fields[1])?,
                fields[2],
                entity(fields[3])?,
            )?))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let revision = store.write(&model, &mutations)?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let assertions = parse_model_assertions(CHECKS)?;
    assert!(
        evaluator
            .run_assertions(&assertions, revision)?
            .compatible()
    );

    for line in data_lines(CHECKS) {
        let fields: Vec<_> = line.split('|').collect();
        if fields.len() != 6 {
            return Err(format!("invalid check corpus line: {line}").into());
        }
        let expected = match fields[0] {
            "allow" => Outcome::Allow,
            "deny" => Outcome::Deny,
            "indeterminate" => Outcome::Indeterminate,
            other => return Err(format!("invalid expected outcome: {other}").into()),
        };
        let mut context = RequestContext::new();
        if fields[5] != "-" {
            let (name, value) = fields[5]
                .split_once('=')
                .ok_or("context entry is missing `=`")?;
            let value = match value {
                "true" => true,
                "false" => false,
                other => return Err(format!("invalid boolean context value: {other}").into()),
            };
            context.insert(name, value)?;
        }
        let request = CheckRequest::new(
            TenantId::new(fields[1])?,
            entity(fields[2])?,
            fields[3],
            entity(fields[4])?,
        )?
        .with_context(context);
        assert_eq!(
            evaluator.check(&request, revision)?.outcome(),
            expected,
            "corpus line: {line}"
        );
    }
    Ok(())
}
