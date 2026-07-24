use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use hdrhistogram::Histogram;
use weave_core::{
    AuthIr, AuthorizationRevision, CheckRequest, EntityRef, EvaluationLimits, Evaluator, Name,
    Revision, TenantId, compile_model,
};

use crate::backend::BenchStore;
use crate::dataset::{DOCUMENT, Record, SPINE_BASE, USER, VIEWER, record_at};
use crate::report::{ConformanceResult, Measurement};

const MODEL: &str = r#"
model storage_bakeoff
type user
type group { relation member: user | group#member }
type folder { relation viewer: user | group#member permission view = viewer }
type document {
  relation parent: folder
  relation viewer: user | group#member
  relation blocked: user
  permission view = (viewer | parent->view) - blocked
}
"#;

#[derive(Clone, Copy, Debug)]
pub enum Scenario {
    Direct,
    Nested,
    Exclusion,
    Parent,
    Deep8,
    Deep32,
    Deep64,
    Deep128,
    Mixed,
}

impl Scenario {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Nested => "nested_group",
            Self::Exclusion => "exclusion",
            Self::Parent => "parent_traversal",
            Self::Deep8 => "deep_8",
            Self::Deep32 => "deep_32",
            Self::Deep64 => "deep_64",
            Self::Deep128 => "deep_128",
            Self::Mixed => "mixed",
        }
    }
}

#[derive(Clone)]
struct RequestCase {
    request: CheckRequest,
    allowed: bool,
}

pub fn model() -> Result<AuthIr> {
    Ok(compile_model(MODEL)?)
}

pub fn run_checks<B: BenchStore>(
    backend: Arc<B>,
    tuples: u64,
    scenario: Scenario,
    threads: usize,
    duration: Duration,
    concurrent_writer: bool,
) -> Result<Measurement> {
    let model = Arc::new(model()?);
    let cases = Arc::new(cases_for(scenario, tuples, 4_096)?);
    let barrier = Arc::new(Barrier::new(threads + 1));
    let stop_writer = Arc::new(AtomicBool::new(false));
    let writer = if concurrent_writer {
        let backend = Arc::clone(&backend);
        let stop = Arc::clone(&stop_writer);
        Some(thread::spawn(move || {
            let mut revision = backend
                .latest_revision()
                .map(|value| value.relationships().as_u64() + 1)
                .unwrap_or(2);
            let mut batch = 0_u64;
            while !stop.load(Ordering::Acquire) {
                let rows: Vec<_> = (0..64_u64)
                    .map(|offset| {
                        (
                            Record::direct(
                                DOCUMENT,
                                8_000_000_000_000_000_000 + batch * 64 + offset,
                                VIEWER,
                                USER,
                                offset,
                            ),
                            revision,
                        )
                    })
                    .collect();
                if backend.apply(&[], &rows, revision).is_err() {
                    break;
                }
                revision = revision.saturating_add(1);
                batch = batch.saturating_add(1);
                thread::sleep(Duration::from_millis(2));
            }
        }))
    } else {
        None
    };

    let mut handles = Vec::with_capacity(threads);
    for thread_index in 0..threads {
        let backend = Arc::clone(&backend);
        let model = Arc::clone(&model);
        let cases = Arc::clone(&cases);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(
            move || -> Result<(Histogram<u64>, u64, u64)> {
                let evaluator = Evaluator::new(&model, backend.as_ref(), evaluation_limits());
                let mut histogram = latency_histogram()?;
                let mut state = (thread_index as u64 + 1).wrapping_mul(0x9e3779b97f4a7c15);
                let mut operations = 0_u64;
                let mut errors = 0_u64;
                let revision = auth_revision(&model, 1);
                barrier.wait();
                let deadline = Instant::now() + duration;
                while Instant::now() < deadline {
                    state = xorshift(state);
                    let case = &cases[state as usize % cases.len()];
                    let started = Instant::now();
                    let result = evaluator.check(&case.request, revision);
                    let nanos = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    histogram.record(nanos.min(60_000_000_000))?;
                    operations += 1;
                    match result {
                        Ok(decision) if decision.allowed() == case.allowed => {}
                        _ => errors += 1,
                    }
                }
                Ok((histogram, operations, errors))
            },
        ));
    }
    barrier.wait();
    let wall_started = Instant::now();
    let mut histogram = latency_histogram()?;
    let mut operations = 0_u64;
    let mut errors = 0_u64;
    for handle in handles {
        let (thread_histogram, thread_operations, thread_errors) = handle
            .join()
            .map_err(|_| anyhow!("benchmark reader thread panicked"))??;
        histogram.add(&thread_histogram)?;
        operations += thread_operations;
        errors += thread_errors;
    }
    let elapsed = wall_started.elapsed();
    stop_writer.store(true, Ordering::Release);
    if let Some(writer) = writer {
        writer
            .join()
            .map_err(|_| anyhow!("benchmark writer thread panicked"))?;
    }
    Ok(measurement(
        MeasurementMeta {
            backend: B::NAME,
            tuples,
            workload: scenario.name(),
            threads,
            concurrent_writer,
        },
        elapsed,
        operations,
        errors,
        &histogram,
    ))
}

pub fn run_batch<B: BenchStore>(
    backend: Arc<B>,
    tuples: u64,
    threads: usize,
    batch_size: usize,
    duration: Duration,
) -> Result<Measurement> {
    let model = Arc::new(model()?);
    let cases = cases_for(Scenario::Mixed, tuples, batch_size)?;
    let requests = Arc::new(
        cases
            .iter()
            .map(|case| case.request.clone())
            .collect::<Vec<_>>(),
    );
    let barrier = Arc::new(Barrier::new(threads + 1));
    let mut handles = Vec::new();
    for _ in 0..threads {
        let backend = Arc::clone(&backend);
        let model = Arc::clone(&model);
        let requests = Arc::clone(&requests);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(
            move || -> Result<(Histogram<u64>, u64, u64)> {
                let evaluator = Evaluator::new(&model, backend.as_ref(), evaluation_limits());
                let mut histogram = latency_histogram()?;
                let mut operations = 0_u64;
                let mut errors = 0_u64;
                let revision = auth_revision(&model, 1);
                barrier.wait();
                let deadline = Instant::now() + duration;
                while Instant::now() < deadline {
                    let started = Instant::now();
                    match evaluator.batch_check(&requests, revision) {
                        Ok(decisions) if decisions.len() == requests.len() => {}
                        _ => errors += u64::try_from(requests.len()).unwrap_or(0),
                    }
                    histogram.record(
                        u64::try_from(started.elapsed().as_nanos())
                            .unwrap_or(u64::MAX)
                            .min(60_000_000_000),
                    )?;
                    operations += u64::try_from(requests.len()).unwrap_or(0);
                }
                Ok((histogram, operations, errors))
            },
        ));
    }
    barrier.wait();
    let started = Instant::now();
    let mut histogram = latency_histogram()?;
    let mut operations = 0;
    let mut errors = 0;
    for handle in handles {
        let (local, count, failures) = handle
            .join()
            .map_err(|_| anyhow!("batch benchmark thread panicked"))??;
        histogram.add(&local)?;
        operations += count;
        errors += failures;
    }
    let workload = format!("batch_check_{batch_size}");
    Ok(measurement(
        MeasurementMeta {
            backend: B::NAME,
            tuples,
            workload: &workload,
            threads,
            concurrent_writer: false,
        },
        started.elapsed(),
        operations,
        errors,
        &histogram,
    ))
}

pub fn run_indexed_list<B: BenchStore>(
    backend: Arc<B>,
    tuples: u64,
    threads: usize,
    duration: Duration,
) -> Result<Measurement> {
    let model = Arc::new(model()?);
    let barrier = Arc::new(Barrier::new(threads + 1));
    let mut handles = Vec::new();
    for _ in 0..threads {
        let backend = Arc::clone(&backend);
        let model = Arc::clone(&model);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(
            move || -> Result<(Histogram<u64>, u64, u64)> {
                let mut histogram = latency_histogram()?;
                let mut operations = 0;
                let mut errors = 0;
                barrier.wait();
                let deadline = Instant::now() + duration;
                while Instant::now() < deadline {
                    let started = Instant::now();
                    match indexed_list(backend.as_ref(), &model, 42, 100) {
                        Ok(count) if count > 0 => {}
                        _ => errors += 1,
                    }
                    histogram.record(
                        u64::try_from(started.elapsed().as_nanos())
                            .unwrap_or(u64::MAX)
                            .min(60_000_000_000),
                    )?;
                    operations += 1;
                }
                Ok((histogram, operations, errors))
            },
        ));
    }
    barrier.wait();
    let started = Instant::now();
    let mut histogram = latency_histogram()?;
    let mut operations = 0;
    let mut errors = 0;
    for handle in handles {
        let (local, count, failures) = handle
            .join()
            .map_err(|_| anyhow!("list benchmark thread panicked"))??;
        histogram.add(&local)?;
        operations += count;
        errors += failures;
    }
    Ok(measurement(
        MeasurementMeta {
            backend: B::NAME,
            tuples,
            workload: "indexed_list_objects_100",
            threads,
            concurrent_writer: false,
        },
        started.elapsed(),
        operations,
        errors,
        &histogram,
    ))
}

pub fn conformance<B: BenchStore>(backend: &B) -> Result<ConformanceResult> {
    let model = model()?;
    let evaluator = Evaluator::new(&model, backend, evaluation_limits());
    let r1 = auth_revision(&model, 1);
    let r2 = auth_revision(&model, 2);
    let mut checks = 0;
    for scenario in [
        Scenario::Direct,
        Scenario::Nested,
        Scenario::Exclusion,
        Scenario::Parent,
        Scenario::Deep8,
        Scenario::Deep32,
        Scenario::Deep64,
        Scenario::Deep128,
    ] {
        let case = cases_for(scenario, 10_000, 1)?
            .into_iter()
            .next()
            .context("missing conformance request")?;
        let decision = evaluator.check(&case.request, r1)?;
        if decision.allowed() != case.allowed {
            return Ok(ConformanceResult {
                backend: B::NAME.to_owned(),
                passed: false,
                checks,
                detail: format!("{} returned the wrong decision", scenario.name()),
            });
        }
        checks += 1;
    }

    let old = record_at(4);
    let replacement = Record::direct(DOCUMENT, old.resource_id, VIEWER, USER, 999);
    backend.apply(&[(old, 1)], &[(replacement, 2)], 2)?;
    let old_request = check(USER, old.subject_id, DOCUMENT, old.resource_id)?;
    let new_request = check(USER, 999, DOCUMENT, old.resource_id)?;
    if !evaluator.check(&old_request, r1)?.allowed()
        || evaluator.check(&old_request, r2)?.allowed()
        || !evaluator.check(&new_request, r2)?.allowed()
    {
        return Ok(ConformanceResult {
            backend: B::NAME.to_owned(),
            passed: false,
            checks,
            detail: "exact historical revision semantics failed".to_owned(),
        });
    }
    checks += 3;
    if evaluator
        .check(&new_request, auth_revision(&model, 999))
        .is_ok()
    {
        return Ok(ConformanceResult {
            backend: B::NAME.to_owned(),
            passed: false,
            checks,
            detail: "future revision did not fail closed".to_owned(),
        });
    }
    checks += 1;
    Ok(ConformanceResult {
        backend: B::NAME.to_owned(),
        passed: true,
        checks,
        detail: "direct, nested, exclusion, parent, depth 8/32/64/128, exact old/new revisions, and fail-closed future revision passed".to_owned(),
    })
}

pub fn cold_first_check<B: BenchStore>(backend: &B) -> Result<Duration> {
    let model = model()?;
    let case = cases_for(Scenario::Direct, 10_000, 1)?
        .into_iter()
        .next()
        .context("missing cold check")?;
    let evaluator = Evaluator::new(&model, backend, evaluation_limits());
    let started = Instant::now();
    let decision = evaluator.check(&case.request, auth_revision(&model, 1))?;
    if !decision.allowed() {
        return Err(anyhow!("cold probe returned deny"));
    }
    Ok(started.elapsed())
}

fn indexed_list<B: BenchStore>(
    backend: &B,
    model: &AuthIr,
    user: u64,
    limit: usize,
) -> Result<usize> {
    let tenant = TenantId::new("t1")?;
    let user = EntityRef::new("user", user.to_string())?;
    let document = Name::new("document")?;
    let group = Name::new("group")?;
    let viewer = Name::new("viewer")?;
    let member = Name::new("member")?;
    let revision = Revision::from_u64(1);
    let authorization_revision = AuthorizationRevision::new(model.id(), revision);
    let mut candidates = BTreeSet::new();
    for tuple in backend.reverse_relation(&tenant, &user, &document, &viewer, revision)? {
        candidates.insert(tuple.resource().clone());
    }
    for membership in backend.reverse_relation(&tenant, &user, &group, &member, revision)? {
        let group_subject = EntityRef::subject_set("group", membership.resource().id(), "member")?;
        for tuple in
            backend.reverse_relation(&tenant, &group_subject, &document, &viewer, revision)?
        {
            candidates.insert(tuple.resource().clone());
        }
    }
    let evaluator = Evaluator::new(model, backend, evaluation_limits());
    let mut allowed = 0;
    for resource in candidates {
        let request = CheckRequest::new(tenant.clone(), user.clone(), "view", resource)?;
        if evaluator.check(&request, authorization_revision)?.allowed() {
            allowed += 1;
            if allowed == limit {
                break;
            }
        }
    }
    Ok(allowed)
}

fn cases_for(scenario: Scenario, tuples: u64, count: usize) -> Result<Vec<RequestCase>> {
    let documents = tuples.saturating_sub(300).max(4) / 4;
    let mut cases = Vec::with_capacity(count);
    for index in 0..count {
        let index_u64 = u64::try_from(index).unwrap_or(0);
        let selected = if matches!(scenario, Scenario::Mixed) {
            match index % 8 {
                0..=2 => Scenario::Direct,
                3 | 4 => Scenario::Nested,
                5 => Scenario::Exclusion,
                6 => Scenario::Deep8,
                _ => Scenario::Deep32,
            }
        } else {
            scenario
        };
        let case = match selected {
            Scenario::Direct => {
                let mut document = (index_u64 * 7919 + 1) % documents;
                if document.is_multiple_of(10) {
                    document = (document + 1) % documents;
                }
                RequestCase {
                    request: check(USER, document % 100_000, DOCUMENT, document)?,
                    allowed: true,
                }
            }
            Scenario::Nested => {
                let document = (index_u64 * 7919 + 3) % documents;
                RequestCase {
                    request: check(USER, (document + 1) % 100_000, DOCUMENT, document)?,
                    allowed: true,
                }
            }
            Scenario::Exclusion => {
                let document = ((index_u64 * 7919) % (documents / 10).max(1)) * 10;
                RequestCase {
                    request: check(USER, document % 100_000, DOCUMENT, document)?,
                    allowed: false,
                }
            }
            Scenario::Parent => RequestCase {
                request: check(USER, 4, DOCUMENT, SPINE_BASE + 4)?,
                allowed: true,
            },
            Scenario::Deep8 => RequestCase {
                request: check(USER, 8, DOCUMENT, SPINE_BASE + 100)?,
                allowed: true,
            },
            Scenario::Deep32 => RequestCase {
                request: check(USER, 32, DOCUMENT, SPINE_BASE + 101)?,
                allowed: true,
            },
            Scenario::Deep64 => RequestCase {
                request: check(USER, 64, DOCUMENT, SPINE_BASE + 102)?,
                allowed: true,
            },
            Scenario::Deep128 => RequestCase {
                request: check(USER, 128, DOCUMENT, SPINE_BASE + 103)?,
                allowed: true,
            },
            Scenario::Mixed => unreachable!(),
        };
        cases.push(case);
    }
    Ok(cases)
}

fn check(
    subject_kind: u8,
    subject_id: u64,
    resource_kind: u8,
    resource_id: u64,
) -> Result<CheckRequest> {
    let subject_kind = match subject_kind {
        USER => "user",
        _ => return Err(anyhow!("unsupported subject kind")),
    };
    let resource_kind = match resource_kind {
        DOCUMENT => "document",
        _ => return Err(anyhow!("unsupported resource kind")),
    };
    Ok(CheckRequest::new(
        TenantId::new("t1")?,
        EntityRef::new(subject_kind, subject_id.to_string())?,
        "view",
        EntityRef::new(resource_kind, resource_id.to_string())?,
    )?)
}

const fn evaluation_limits() -> EvaluationLimits {
    EvaluationLimits {
        max_depth: 256,
        max_work: 100_000,
        max_witness_tuples: 256,
        max_page_size: 1_000,
        max_write_batch: 100_000,
        max_contextual_tuples: 1_000,
    }
}

fn auth_revision(model: &AuthIr, revision: u64) -> AuthorizationRevision {
    AuthorizationRevision::new(model.id(), Revision::from_u64(revision))
}

fn latency_histogram() -> Result<Histogram<u64>> {
    Ok(Histogram::new_with_bounds(1, 60_000_000_000, 3)?)
}

struct MeasurementMeta<'a> {
    backend: &'a str,
    tuples: u64,
    workload: &'a str,
    threads: usize,
    concurrent_writer: bool,
}

fn measurement(
    meta: MeasurementMeta<'_>,
    elapsed: Duration,
    operations: u64,
    errors: u64,
    histogram: &Histogram<u64>,
) -> Measurement {
    Measurement {
        backend: meta.backend.to_owned(),
        tuples: meta.tuples,
        workload: meta.workload.to_owned(),
        threads: meta.threads,
        concurrent_writer: meta.concurrent_writer,
        duration_seconds: elapsed.as_secs_f64(),
        operations,
        operations_per_second: operations as f64 / elapsed.as_secs_f64(),
        p50_us: histogram.value_at_quantile(0.50) as f64 / 1_000.0,
        p95_us: histogram.value_at_quantile(0.95) as f64 / 1_000.0,
        p99_us: histogram.value_at_quantile(0.99) as f64 / 1_000.0,
        max_us: histogram.max() as f64 / 1_000.0,
        errors,
    }
}

const fn xorshift(mut value: u64) -> u64 {
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    value
}
