use std::error::Error;

use weave_core::{
    CheckRequest, EntityRef, EvaluationLimits, Evaluator, Mutation, RelationshipTuple, TenantId,
    compile_model,
};
use weave_memory::MemoryStore;

fn main() -> Result<(), Box<dyn Error>> {
    let model = compile_model(
        r#"
model example_v1
type user
type document {
  relation viewer: user
  permission view = viewer
}
"#,
    )?;
    let tenant = TenantId::new("acme")?;
    let alice = EntityRef::new("user", "alice")?;
    let report = EntityRef::new("document", "report")?;
    let store = MemoryStore::new();
    let revision = store.write(
        &model,
        &[Mutation::Touch(RelationshipTuple::new(
            tenant.clone(),
            report.clone(),
            "viewer",
            alice.clone(),
        )?)],
    )?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let request = CheckRequest::new(tenant, alice, "view", report)?;
    let decision = evaluator.check(&request, revision)?;

    println!("outcome={:?} revision={}", decision.outcome(), revision);
    Ok(())
}
