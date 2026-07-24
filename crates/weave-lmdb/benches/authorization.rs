use std::error::Error;
use std::hint::black_box;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Instant;

use tempfile::TempDir;
use weave_core::{
    CheckRequest, EntityRef, EvaluationLimits, Evaluator, ListObjectsRequest, Mutation,
    RelationshipReader, RelationshipTuple, TenantId, compile_model,
};
use weave_lmdb::{LmdbOptions, LmdbStore};

const MODEL: &str = r#"
model benchmark_v1
type user
type document {
  relation viewer: user
  permission view = viewer
}
"#;

fn main() -> Result<(), Box<dyn Error>> {
    let tuple_count = std::env::var("WEAVE_BENCH_TUPLES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(100_000_usize);
    let check_count = std::env::var("WEAVE_BENCH_CHECKS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(200_000_usize);
    let directory = TempDir::new()?;
    let model = Arc::new(compile_model(MODEL)?);
    let tenant = TenantId::new("acme")?;
    let alice = EntityRef::new("user", "alice")?;
    let bob = EntityRef::new("user", "bob")?;
    let limits = EvaluationLimits {
        max_work: tuple_count.saturating_add(10_000),
        ..EvaluationLimits::default()
    };
    let store = Arc::new(LmdbStore::open_with_options(
        directory.path(),
        &model,
        LmdbOptions::new().max_history_revisions(128),
    )?);
    let load_started = Instant::now();
    let mut revision = store.latest_revision()?;
    for start in (0..tuple_count).step_by(100_000) {
        let end = start.saturating_add(100_000).min(tuple_count);
        let mutations = (start..end)
            .map(|index| {
                RelationshipTuple::new(
                    tenant.clone(),
                    EntityRef::new("document", format!("doc-{index:09}"))?,
                    "viewer",
                    if index % 100 == 0 {
                        alice.clone()
                    } else {
                        bob.clone()
                    },
                )
                .map(Mutation::Touch)
            })
            .collect::<Result<Vec<_>, _>>()?;
        revision = store.write(&model, &mutations)?;
    }
    store.sync()?;
    let load_elapsed = load_started.elapsed();
    let request = CheckRequest::new(
        tenant.clone(),
        alice.clone(),
        "view",
        EntityRef::new("document", "doc-000000000")?,
    )?;

    for _ in 0..10_000 {
        black_box(Evaluator::new(&model, store.as_ref(), limits).check(&request, revision)?);
    }

    println!(
        "load tuples={} elapsed_ms={:.2} tuples_per_second={:.0} bytes={}",
        tuple_count,
        load_elapsed.as_secs_f64() * 1_000.0,
        tuple_count as f64 / load_elapsed.as_secs_f64(),
        directory_size(directory.path())?
    );
    for readers in [1_usize, 8, 32] {
        let (mut latencies, elapsed) = concurrent_checks(
            Arc::clone(&model),
            Arc::clone(&store),
            request.clone(),
            revision,
            readers,
            check_count,
            limits,
        )?;
        latencies.sort_unstable();
        println!(
            "check readers={} operations={} checks_per_second={:.0} p50_us={:.2} p95_us={:.2} p99_us={:.2}",
            readers,
            latencies.len(),
            latencies.len() as f64 / elapsed.as_secs_f64(),
            percentile(&latencies, 50) as f64 / 1_000.0,
            percentile(&latencies, 95) as f64 / 1_000.0,
            percentile(&latencies, 99) as f64 / 1_000.0,
        );
    }

    let evaluator = Evaluator::new(&model, store.as_ref(), limits);
    let batch = vec![request; 64];
    let started = Instant::now();
    for _ in 0..2_000 {
        black_box(evaluator.batch_check(&batch, revision)?);
    }
    println!(
        "batch size=64 checks_per_second={:.0}",
        128_000.0 / started.elapsed().as_secs_f64()
    );

    let list = ListObjectsRequest::new(tenant, alice, "view", "document", 100, None)?;
    let mut list_latencies = Vec::with_capacity(200);
    for _ in 0..200 {
        let started = Instant::now();
        black_box(evaluator.list_objects(&list, revision)?);
        list_latencies.push(started.elapsed().as_nanos() as u64);
    }
    list_latencies.sort_unstable();
    println!(
        "indexed_list_objects candidates={} page_size=100 p50_us={:.2} p95_us={:.2} p99_us={:.2}",
        tuple_count / 100,
        percentile(&list_latencies, 50) as f64 / 1_000.0,
        percentile(&list_latencies, 95) as f64 / 1_000.0,
        percentile(&list_latencies, 99) as f64 / 1_000.0,
    );

    let churn_tuple = RelationshipTuple::new(
        TenantId::new("acme")?,
        EntityRef::new("document", "prune-boundary")?,
        "viewer",
        EntityRef::new("user", "alice")?,
    )?;
    let churn_request = CheckRequest::new(
        TenantId::new("acme")?,
        EntityRef::new("user", "alice")?,
        "view",
        EntityRef::new("document", "prune-boundary")?,
    )?;
    let mut boundary_latencies = Vec::with_capacity(256);
    for generation in 0..256 {
        let mutation = if generation & 1 == 0 {
            Mutation::Touch(churn_tuple.clone())
        } else {
            Mutation::Delete(churn_tuple.clone())
        };
        let started = Instant::now();
        let revision = store.write(&model, &[mutation])?;
        black_box(Evaluator::new(&model, store.as_ref(), limits).check(&churn_request, revision)?);
        boundary_latencies.push(started.elapsed().as_nanos() as u64);
    }
    boundary_latencies.sort_unstable();
    println!(
        "prune_boundary revisions=256 retention=128 p50_us={:.2} p95_us={:.2} p99_us={:.2} oldest={}",
        percentile(&boundary_latencies, 50) as f64 / 1_000.0,
        percentile(&boundary_latencies, 95) as f64 / 1_000.0,
        percentile(&boundary_latencies, 99) as f64 / 1_000.0,
        store.stats()?.oldest_relationship_revision,
    );
    Ok(())
}

fn concurrent_checks(
    model: Arc<weave_core::AuthIr>,
    store: Arc<LmdbStore>,
    request: CheckRequest,
    revision: weave_core::AuthorizationRevision,
    readers: usize,
    operations: usize,
    limits: EvaluationLimits,
) -> Result<(Vec<u64>, std::time::Duration), Box<dyn Error>> {
    let barrier = Arc::new(Barrier::new(readers + 1));
    let per_reader = operations / readers;
    let mut handles = Vec::new();
    for _ in 0..readers {
        let model = Arc::clone(&model);
        let store = Arc::clone(&store);
        let request = request.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || -> Result<Vec<u64>, String> {
            let evaluator = Evaluator::new(&model, store.as_ref(), limits);
            let mut samples = Vec::with_capacity(per_reader);
            barrier.wait();
            for _ in 0..per_reader {
                let started = Instant::now();
                black_box(
                    evaluator
                        .check(&request, revision)
                        .map_err(|error| error.to_string())?,
                );
                samples.push(started.elapsed().as_nanos() as u64);
            }
            Ok(samples)
        }));
    }
    let started = Instant::now();
    barrier.wait();
    let mut samples = Vec::with_capacity(per_reader * readers);
    for handle in handles {
        samples.extend(handle.join().map_err(|_| "benchmark reader panicked")??);
    }
    Ok((samples, started.elapsed()))
}

fn percentile(sorted: &[u64], percentile: usize) -> u64 {
    sorted[(sorted.len() - 1) * percentile / 100]
}

fn directory_size(path: &Path) -> Result<u64, std::io::Error> {
    let mut size = 0_u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            size = size.saturating_add(directory_size(&entry.path())?);
        } else {
            size = size.saturating_add(metadata.len());
        }
    }
    Ok(size)
}
