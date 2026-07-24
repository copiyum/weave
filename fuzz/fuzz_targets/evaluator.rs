#![no_main]

use libfuzzer_sys::fuzz_target;
use weave_core::{
    CheckRequest, EntityRef, EvaluationLimits, Evaluator, MemoryStore, Mutation,
    RelationshipTuple, TenantId, compile_model,
};

const MODEL: &str = r#"
schema v1
model fuzz
type user
type group {
  relation member: user | group#member
}
type document {
  relation viewer: user | group#member
  relation blocked: user
  permission view = viewer - blocked
}
"#;

fuzz_target!(|data: &[u8]| {
    let Ok(model) = compile_model(MODEL) else {
        return;
    };
    let tenant = match TenantId::new("fuzz") {
        Ok(value) => value,
        Err(_) => return,
    };
    let store = MemoryStore::new(&model);
    let mut mutations = Vec::new();
    for (index, chunk) in data.chunks(3).take(128).enumerate() {
        if chunk.len() != 3 {
            break;
        }
        let resource = match EntityRef::new("document", format!("d{}", chunk[0] % 16)) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let subject = match EntityRef::new("user", format!("u{}", chunk[1] % 16)) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let relation = if chunk[2] & 1 == 0 {
            "viewer"
        } else {
            "blocked"
        };
        let Ok(tuple) = RelationshipTuple::new(tenant.clone(), resource, relation, subject) else {
            continue;
        };
        mutations.push(if index & 1 == 0 {
            Mutation::Touch(tuple)
        } else {
            Mutation::Delete(tuple)
        });
    }
    let Ok(revision) = store.write(&model, &mutations) else {
        return;
    };
    let Some(subject_id) = data.first() else {
        return;
    };
    let Some(resource_id) = data.get(1) else {
        return;
    };
    let Ok(request) = CheckRequest::new(
        tenant,
        match EntityRef::new("user", format!("u{}", subject_id % 16)) {
            Ok(value) => value,
            Err(_) => return,
        },
        "view",
        match EntityRef::new("document", format!("d{}", resource_id % 16)) {
            Ok(value) => value,
            Err(_) => return,
        },
    ) else {
        return;
    };
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let _ = evaluator.check(&request, revision);
});
