use std::error::Error;
use std::hint::black_box;
use std::time::{Duration, Instant};

use weave_core::{
    CheckRequest, EntityRef, EvaluationLimits, Evaluator, ListObjectsRequest, Mutation,
    RelationshipTuple, TenantId, compile_model,
};
use weave_memory::MemoryStore;

const MODEL: &str = r#"
model benchmark_v1
type user
type group { relation member: user | group#member }
type folder {
  relation parent: folder
  relation viewer: user | group#member
  permission view = viewer | parent->view
}
type document {
  relation parent: folder
  relation viewer: user | group#member
  permission view = viewer | parent->view
}
"#;

fn entity(kind: &str, id: impl Into<String>) -> Result<EntityRef, Box<dyn Error>> {
    Ok(EntityRef::new(kind, id.into())?)
}

fn relationship(
    tenant: &TenantId,
    resource: EntityRef,
    relation: &str,
    subject: EntityRef,
) -> Result<RelationshipTuple, Box<dyn Error>> {
    Ok(RelationshipTuple::new(
        tenant.clone(),
        resource,
        relation,
        subject,
    )?)
}

fn main() -> Result<(), Box<dyn Error>> {
    let profile = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "direct".to_owned());
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("benchmark")?;
    let alice = entity("user", "alice")?;
    let store = MemoryStore::new();

    let (mutations, request) = match profile.as_str() {
        "direct" => (
            vec![Mutation::Touch(relationship(
                &tenant,
                entity("document", "report")?,
                "viewer",
                alice.clone(),
            )?)],
            CheckRequest::new(
                tenant.clone(),
                alice.clone(),
                "view",
                entity("document", "report")?,
            )?,
        ),
        "deep" => {
            let depth = 8;
            let mut mutations = vec![Mutation::Touch(relationship(
                &tenant,
                entity("folder", "0")?,
                "viewer",
                alice.clone(),
            )?)];
            for index in 1..depth {
                mutations.push(Mutation::Touch(relationship(
                    &tenant,
                    entity("folder", index.to_string())?,
                    "parent",
                    entity("folder", (index - 1).to_string())?,
                )?));
            }
            mutations.push(Mutation::Touch(relationship(
                &tenant,
                entity("document", "report")?,
                "parent",
                entity("folder", (depth - 1).to_string())?,
            )?));
            (
                mutations,
                CheckRequest::new(
                    tenant.clone(),
                    alice.clone(),
                    "view",
                    entity("document", "report")?,
                )?,
            )
        }
        "negative" => {
            let mutations = (0..1_000)
                .map(|index| {
                    Ok(Mutation::Touch(relationship(
                        &tenant,
                        entity("document", "report")?,
                        "viewer",
                        entity("user", format!("user_{index}"))?,
                    )?))
                })
                .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
            (
                mutations,
                CheckRequest::new(
                    tenant.clone(),
                    alice.clone(),
                    "view",
                    entity("document", "report")?,
                )?,
            )
        }
        "list" => {
            let mutations = (0..1_000)
                .map(|index| {
                    Ok(Mutation::Touch(relationship(
                        &tenant,
                        entity("document", format!("document_{index:04}"))?,
                        "viewer",
                        alice.clone(),
                    )?))
                })
                .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
            (
                mutations,
                CheckRequest::new(
                    tenant.clone(),
                    alice.clone(),
                    "view",
                    entity("document", "document_0000")?,
                )?,
            )
        }
        _ => return Err("profile must be direct, deep, negative, or list".into()),
    };

    let revision = store.write(&model, &mutations)?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    if profile == "list" {
        let list = ListObjectsRequest::new(tenant, alice, "view", "document", 100, None)?;
        for _ in 0..10 {
            black_box(evaluator.list_objects(&list, revision)?);
        }
        let started = Instant::now();
        let mut operations = 0_u64;
        while started.elapsed() < Duration::from_secs(2) {
            black_box(evaluator.list_objects(&list, revision)?);
            operations += 1;
        }
        report(&profile, operations, started.elapsed(), mutations.len());
    } else {
        for _ in 0..1_000 {
            black_box(evaluator.check(&request, revision)?);
        }
        let started = Instant::now();
        let mut operations = 0_u64;
        while started.elapsed() < Duration::from_secs(2) {
            black_box(evaluator.check(&request, revision)?);
            operations += 1;
        }
        report(&profile, operations, started.elapsed(), mutations.len());
    }
    Ok(())
}

fn report(profile: &str, operations: u64, elapsed: Duration, tuples: usize) {
    let seconds = elapsed.as_secs_f64();
    let per_second = operations as f64 / seconds;
    let nanoseconds = elapsed.as_nanos() as f64 / operations as f64;
    println!("profile={profile}");
    println!("tuples={tuples}");
    println!("operations={operations}");
    println!("elapsed_seconds={seconds:.3}");
    println!("operations_per_second={per_second:.0}");
    println!("nanoseconds_per_operation={nanoseconds:.0}");
    println!("rust_version_floor={}", env!("CARGO_PKG_RUST_VERSION"));
    println!("target={}-{}", std::env::consts::ARCH, std::env::consts::OS);
}
