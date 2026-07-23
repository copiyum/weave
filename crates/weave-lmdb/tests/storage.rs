use std::error::Error;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use weave_core::{
    AuthIr, AuthorizationRevision, CheckRequest, EntityRef, EvaluationError, EvaluationLimits,
    Evaluator, InputErrorKind, ListObjectsRequest, MemoryStore, Mutation, Name, Outcome,
    RelationshipFilter, RelationshipReader, RelationshipSnapshot, RelationshipTuple, Revision,
    TenantId, compile_model,
};
use weave_lmdb::{LmdbError, LmdbOptions, LmdbStore};

const MODEL: &str = r#"
model durable_v1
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
  relation blocked: user
  permission view = (viewer | parent->view) - blocked
}
"#;

fn entity(kind: &str, id: &str) -> Result<EntityRef, Box<dyn Error>> {
    Ok(EntityRef::new(kind, id)?)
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

fn decision(
    store: &LmdbStore,
    revision: AuthorizationRevision,
    resource_id: &str,
) -> Result<Outcome, Box<dyn Error>> {
    let model = compile_model(MODEL)?;
    let request = CheckRequest::new(
        TenantId::new("acme")?,
        entity("user", "alice")?,
        "view",
        entity("document", resource_id)?,
    )?;
    Ok(Evaluator::new(&model, store, EvaluationLimits::default())
        .check(&request, revision)?
        .outcome())
}

fn auth(model: &AuthIr, revision: Revision) -> AuthorizationRevision {
    AuthorizationRevision::new(model.id(), revision)
}

#[test]
fn preserves_exact_revisions_across_delete_retouch_and_reopen() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let relationship = tuple(
        &tenant,
        "document",
        "report",
        "viewer",
        entity("user", "alice")?,
    )?;
    let revisions = {
        let store = LmdbStore::open(directory.path(), &model)?;
        let r1 = store.write(&model, &[Mutation::Touch(relationship.clone())])?;
        let r2 = store.write(&model, &[Mutation::Delete(relationship.clone())])?;
        let r3 = store.write(&model, &[Mutation::Touch(relationship)])?;
        store.sync()?;
        assert_eq!(
            decision(&store, auth(&model, Revision::INITIAL), "report")?,
            Outcome::Deny
        );
        assert_eq!(decision(&store, r1, "report")?, Outcome::Allow);
        assert_eq!(decision(&store, r2, "report")?, Outcome::Deny);
        assert_eq!(decision(&store, r3, "report")?, Outcome::Allow);
        [r1, r2, r3]
    };

    let reopened = LmdbStore::open(directory.path(), &model)?;
    assert_eq!(reopened.latest_revision()?, revisions[2]);
    assert_eq!(decision(&reopened, revisions[0], "report")?, Outcome::Allow);
    assert_eq!(decision(&reopened, revisions[1], "report")?, Outcome::Deny);
    assert_eq!(decision(&reopened, revisions[2], "report")?, Outcome::Allow);
    Ok(())
}

#[test]
fn model_activation_preserves_old_pairs_and_rejects_forged_pairs() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let old_model = compile_model(MODEL)?;
    let new_model = compile_model(&MODEL.replace("durable_v1", "durable_v2"))?;
    let tenant = TenantId::new("acme")?;
    let relationship = tuple(
        &tenant,
        "document",
        "report",
        "viewer",
        entity("user", "alice")?,
    )?;
    let old_revision = {
        let store = LmdbStore::open(directory.path(), &old_model)?;
        store.write(&old_model, &[Mutation::Touch(relationship)])?
    };

    let store = LmdbStore::open(directory.path(), &new_model)?;
    let new_revision = store.latest_revision()?;
    assert_ne!(old_revision.model(), new_revision.model());
    assert_eq!(
        new_revision.relationships(),
        Revision::from_u64(old_revision.relationships().as_u64() + 1)
    );
    assert_eq!(decision(&store, old_revision, "report")?, Outcome::Allow);
    let request = CheckRequest::new(
        tenant,
        entity("user", "alice")?,
        "view",
        entity("document", "report")?,
    )?;
    assert_eq!(
        Evaluator::new(&new_model, &store, EvaluationLimits::default())
            .check(&request, new_revision)?
            .outcome(),
        Outcome::Allow
    );
    assert!(matches!(
        store.write(&old_model, &[]),
        Err(LmdbError::ModelMismatch)
    ));
    let forged = AuthorizationRevision::new(old_model.id(), new_revision.relationships());
    let error = store
        .snapshot(forged)
        .err()
        .ok_or("forged model/data pair was accepted")?;
    assert_eq!(error.kind(), weave_core::EvaluationErrorKind::ModelMismatch);
    Ok(())
}

#[test]
fn evaluates_nested_groups_traversal_exclusions_and_batch_from_one_snapshot()
-> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = LmdbStore::open(directory.path(), &model)?;
    let revision = store.write(
        &model,
        &[
            Mutation::Touch(tuple(&tenant, "group", "eng", "member", alice.clone())?),
            Mutation::Touch(tuple(
                &tenant,
                "folder",
                "engineering",
                "viewer",
                EntityRef::subject_set("group", "eng", "member")?,
            )?),
            Mutation::Touch(tuple(
                &tenant,
                "document",
                "report",
                "parent",
                entity("folder", "engineering")?,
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
        ],
    )?;
    let evaluator = Evaluator::new(&model, &store, EvaluationLimits::default());
    let requests = [
        CheckRequest::new(
            tenant.clone(),
            alice.clone(),
            "view",
            entity("document", "report")?,
        )?,
        CheckRequest::new(tenant, alice, "view", entity("document", "secret")?)?,
    ];
    let decisions = evaluator.batch_check(&requests, revision)?;
    assert_eq!(decisions[0].outcome(), Outcome::Allow);
    assert_eq!(decisions[1].outcome(), Outcome::Deny);
    Ok(())
}

#[test]
fn memory_and_lmdb_have_exact_revision_conformance() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let memory = MemoryStore::new(&model);
    let lmdb = LmdbStore::open(directory.path(), &model)?;
    let membership = tuple(&tenant, "group", "eng", "member", alice.clone())?;
    let viewer = tuple(
        &tenant,
        "document",
        "report",
        "viewer",
        EntityRef::subject_set("group", "eng", "member")?,
    )?;
    let blocked = tuple(&tenant, "document", "report", "blocked", alice.clone())?;
    let batches = [
        vec![Mutation::Touch(membership.clone()), Mutation::Touch(viewer)],
        vec![Mutation::Touch(blocked.clone())],
        vec![Mutation::Delete(blocked)],
        vec![Mutation::Delete(membership)],
    ];
    let mut revisions = Vec::new();
    for batch in batches {
        let memory_revision = memory.write(&model, &batch)?;
        let lmdb_revision = lmdb.write(&model, &batch)?;
        assert_eq!(lmdb_revision, memory_revision);
        revisions.push(lmdb_revision);
    }
    let request = CheckRequest::new(
        tenant.clone(),
        alice.clone(),
        "view",
        entity("document", "report")?,
    )?;
    for revision in [auth(&model, Revision::INITIAL)]
        .into_iter()
        .chain(revisions)
    {
        let memory_decision = Evaluator::new(&model, &memory, EvaluationLimits::default())
            .check(&request, revision)?;
        let lmdb_decision =
            Evaluator::new(&model, &lmdb, EvaluationLimits::default()).check(&request, revision)?;
        assert_eq!(lmdb_decision.outcome(), memory_decision.outcome());
        assert_eq!(lmdb_decision.witness(), memory_decision.witness());
        assert_eq!(lmdb_decision.cost(), memory_decision.cost());

        let list =
            ListObjectsRequest::new(tenant.clone(), alice.clone(), "view", "document", 10, None)?;
        let memory_page = Evaluator::new(&model, &memory, EvaluationLimits::default())
            .list_objects(&list, revision)?;
        let lmdb_page = Evaluator::new(&model, &lmdb, EvaluationLimits::default())
            .list_objects(&list, revision)?;
        assert_eq!(lmdb_page.objects(), memory_page.objects());
    }
    Ok(())
}

#[test]
fn invalid_batch_and_no_op_batch_do_not_publish_a_revision() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let valid = tuple(
        &tenant,
        "document",
        "report",
        "viewer",
        entity("user", "alice")?,
    )?;
    let invalid = tuple(
        &tenant,
        "document",
        "report",
        "viewer",
        entity("group", "eng")?,
    )?;
    let store = LmdbStore::open(directory.path(), &model)?;

    let error = store
        .write(
            &model,
            &[Mutation::Touch(valid.clone()), Mutation::Touch(invalid)],
        )
        .expect_err("invalid batch must fail");
    match error {
        LmdbError::InvalidTuple(input) => {
            assert_eq!(input.kind(), InputErrorKind::InvalidSubjectType);
        }
        other => return Err(format!("unexpected error: {other}").into()),
    }
    assert_eq!(store.latest_revision()?, auth(&model, Revision::INITIAL));
    assert_eq!(
        store.write(&model, &[Mutation::Delete(valid)])?,
        auth(&model, Revision::INITIAL)
    );
    Ok(())
}

#[test]
fn supports_maximum_length_unicode_ids_without_large_lmdb_keys() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("租户".repeat(64))?;
    let id = "🦀".repeat(512);
    let store = LmdbStore::open(directory.path(), &model)?;
    let relationship = tuple(&tenant, "document", &id, "viewer", entity("user", &id)?)?;
    let revision = store.write(&model, &[Mutation::Touch(relationship)])?;
    let snapshot = store.snapshot(revision)?;
    let rows =
        snapshot.read_relation(&tenant, &entity("document", &id)?, &Name::new("viewer")?, 2)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subject().id(), id);
    Ok(())
}

#[test]
fn relation_fanout_is_bounded_by_the_work_budget() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let store = LmdbStore::open(directory.path(), &model)?;
    let mutations = ["alice", "bob", "carol"]
        .into_iter()
        .map(|subject| {
            tuple(
                &tenant,
                "document",
                "report",
                "viewer",
                entity("user", subject)?,
            )
            .map(Mutation::Touch)
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let revision = store.write(&model, &mutations)?;
    let snapshot = store.snapshot(revision)?;
    assert_eq!(
        snapshot
            .read_relation(
                &tenant,
                &entity("document", "report")?,
                &Name::new("viewer")?,
                2,
            )?
            .len(),
        2
    );
    drop(snapshot);

    let limits = EvaluationLimits {
        max_work: 4,
        ..EvaluationLimits::default()
    };
    let request = CheckRequest::new(
        tenant,
        entity("user", "nobody")?,
        "view",
        entity("document", "report")?,
    )?;
    let error = Evaluator::new(&model, &store, limits)
        .check(&request, revision)
        .err()
        .ok_or("relation fanout unexpectedly ignored the work budget")?;
    assert_eq!(
        error.kind(),
        weave_core::EvaluationErrorKind::BudgetExceeded
    );
    Ok(())
}

#[test]
fn readers_and_writer_share_consistent_snapshots() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = Arc::new(compile_model(MODEL)?);
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = Arc::new(LmdbStore::open_with_options(
        directory.path(),
        &model,
        LmdbOptions::new().map_size(256 << 20).max_readers(64),
    )?);
    let first = tuple(&tenant, "document", "doc-0", "viewer", alice.clone())?;
    let stable_revision = store.write(&model, &[Mutation::Touch(first)])?;

    let mut readers = Vec::new();
    for _ in 0..8 {
        let store = Arc::clone(&store);
        let model = Arc::clone(&model);
        let tenant = tenant.clone();
        let alice = alice.clone();
        readers.push(thread::spawn(move || -> Result<(), String> {
            let request = CheckRequest::new(
                tenant,
                alice,
                "view",
                EntityRef::new("document", "doc-0").map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            let evaluator = Evaluator::new(&model, store.as_ref(), EvaluationLimits::default());
            for _ in 0..500 {
                let result = evaluator
                    .check(&request, stable_revision)
                    .map_err(|error| error.to_string())?;
                if result.outcome() != Outcome::Allow || result.revision() != stable_revision {
                    return Err("reader observed an inconsistent snapshot".to_owned());
                }
            }
            Ok(())
        }));
    }

    for index in 1..=100 {
        let relationship = tuple(
            &tenant,
            "document",
            &format!("doc-{index}"),
            "viewer",
            alice.clone(),
        )?;
        store.write(&model, &[Mutation::Touch(relationship)])?;
    }
    for reader in readers {
        reader.join().map_err(|_| "reader thread panicked")??;
    }
    assert_eq!(decision(&store, stable_revision, "doc-0")?, Outcome::Allow);
    Ok(())
}

#[test]
fn rejects_invalid_environment_options() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    assert!(matches!(
        LmdbStore::open_with_options(directory.path(), &model, LmdbOptions::new().map_size(0)),
        Err(LmdbError::InvalidOption(_))
    ));
    assert!(matches!(
        LmdbStore::open_with_options(directory.path(), &model, LmdbOptions::new().max_readers(0)),
        Err(LmdbError::InvalidOption(_))
    ));
    assert!(matches!(
        LmdbStore::open_with_options(
            directory.path(),
            &model,
            LmdbOptions::new().max_history_revisions(0),
        ),
        Err(LmdbError::InvalidOption(_))
    ));
    Ok(())
}

#[test]
fn retention_prunes_only_unavailable_history() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let relationship = tuple(
        &tenant,
        "document",
        "report",
        "viewer",
        entity("user", "alice")?,
    )?;
    let retained_relationship = tuple(
        &tenant,
        "document",
        "retained",
        "viewer",
        entity("user", "alice")?,
    )?;
    let store = LmdbStore::open_with_options(
        directory.path(),
        &model,
        LmdbOptions::new().max_history_revisions(3),
    )?;
    let r1 = store.write(&model, &[Mutation::Touch(relationship.clone())])?;
    let r2 = store.write(&model, &[Mutation::Delete(relationship.clone())])?;
    let r3 = store.write(&model, &[Mutation::Touch(retained_relationship.clone())])?;
    let r4 = store.write(&model, &[Mutation::Delete(retained_relationship)])?;

    assert_eq!(
        store.stats()?.oldest_relationship_revision,
        Revision::from_u64(2)
    );
    let pruned = store
        .snapshot(r1)
        .err()
        .ok_or("pruned revision remained readable")?;
    assert_eq!(
        pruned.kind(),
        weave_core::EvaluationErrorKind::RevisionUnavailable
    );
    assert_eq!(decision(&store, r2, "report")?, Outcome::Deny);
    assert_eq!(decision(&store, r3, "report")?, Outcome::Deny);
    assert_eq!(decision(&store, r4, "report")?, Outcome::Deny);
    assert_eq!(store.prune_history()?, Revision::from_u64(2));
    let reinserted = store.write(&model, &[Mutation::Touch(relationship)])?;
    assert_eq!(decision(&store, reinserted, "report")?, Outcome::Allow);
    Ok(())
}

#[test]
fn reader_pinned_before_symbol_gc_keeps_its_exact_snapshot() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let old = tuple(
        &tenant,
        "document",
        "reused",
        "viewer",
        entity("user", "alice")?,
    )?;
    let store = LmdbStore::open_with_options(
        directory.path(),
        &model,
        LmdbOptions::new().max_history_revisions(2),
    )?;
    let r1 = store.write(&model, &[Mutation::Touch(old.clone())])?;
    let pinned = store.snapshot(r1)?;

    store.write(&model, &[Mutation::Delete(old.clone())])?;
    store.write(
        &model,
        &[Mutation::Touch(tuple(
            &tenant,
            "document",
            "other",
            "viewer",
            entity("user", "alice")?,
        )?)],
    )?;
    let current = store.write(&model, &[Mutation::Touch(old)])?;

    let rows = pinned.read_relation(
        &tenant,
        &entity("document", "reused")?,
        &Name::new("viewer")?,
        2,
    )?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].resource().id(), "reused");
    drop(pinned);
    assert_eq!(decision(&store, current, "reused")?, Outcome::Allow);
    Ok(())
}

#[test]
fn compact_backup_restores_exact_revisions() -> Result<(), Box<dyn Error>> {
    let source = TempDir::new()?;
    let destination = TempDir::new()?;
    let restore_path = destination.path().join("restored");
    let backup_path = destination.path().join("weave.backup");
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let relationship = tuple(
        &tenant,
        "document",
        "report",
        "viewer",
        entity("user", "alice")?,
    )?;
    let store = LmdbStore::open(source.path(), &model)?;
    let allow = store.write(&model, &[Mutation::Touch(relationship.clone())])?;
    let deny = store.write(&model, &[Mutation::Delete(relationship)])?;
    store.backup(&backup_path)?;

    let restored = LmdbStore::restore(&backup_path, &restore_path, &model, LmdbOptions::new())?;
    assert_eq!(restored.latest_revision()?, deny);
    assert_eq!(decision(&restored, allow, "report")?, Outcome::Allow);
    assert_eq!(decision(&restored, deny, "report")?, Outcome::Deny);
    assert_eq!(restored.stats()?.live_tuples, 0);
    assert!(matches!(
        LmdbStore::restore(&backup_path, &restore_path, &model, LmdbOptions::new(),),
        Err(LmdbError::RestoreTargetNotEmpty)
    ));
    Ok(())
}

#[test]
fn map_full_write_is_atomic_and_the_store_remains_usable() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let store = LmdbStore::open_with_options(
        directory.path(),
        &model,
        LmdbOptions::new().map_size(1 << 20),
    )?;
    let oversized = (0..10_000)
        .map(|index| {
            tuple(
                &tenant,
                "document",
                &format!("large-{index:05}-{}", "x".repeat(128)),
                "viewer",
                alice.clone(),
            )
            .map(Mutation::Touch)
        })
        .collect::<Result<Vec<_>, _>>()?;

    assert!(matches!(
        store.write(&model, &oversized),
        Err(LmdbError::Database(heed::Error::Mdb(
            heed::MdbError::MapFull
        )))
    ));
    assert_eq!(store.latest_revision()?, auth(&model, Revision::INITIAL));
    let revision = store.write(
        &model,
        &[Mutation::Touch(tuple(
            &tenant, "document", "small", "viewer", alice,
        )?)],
    )?;
    assert_eq!(revision.relationships(), Revision::from_u64(1));
    assert_eq!(decision(&store, revision, "small")?, Outcome::Allow);
    Ok(())
}

#[test]
fn separate_handles_observe_new_commits() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let store = LmdbStore::open(directory.path(), &model)?;
    let status = Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "external_writer_helper"])
        .env("WEAVE_LMDB_EXTERNAL_PATH", directory.path())
        .status()?;
    assert!(status.success());

    let revision = auth(&model, Revision::from_u64(1));
    assert_eq!(store.latest_revision()?, revision);
    assert_eq!(decision(&store, revision, "shared")?, Outcome::Allow);
    Ok(())
}

#[test]
fn list_objects_uses_the_reverse_index_for_direct_relations() -> Result<(), Box<dyn Error>> {
    const DIRECT_MODEL: &str = r#"
model direct_v1
type user
type document {
  relation viewer: user
  permission view = viewer
}
"#;
    let directory = TempDir::new()?;
    let model = compile_model(DIRECT_MODEL)?;
    let tenant = TenantId::new("acme")?;
    let inner = LmdbStore::open(directory.path(), &model)?;
    let mut mutations = Vec::new();
    for index in 0..1_000 {
        mutations.push(Mutation::Touch(tuple(
            &tenant,
            "document",
            &format!("other-{index:04}"),
            "viewer",
            entity("user", "bob")?,
        )?));
    }
    mutations.push(Mutation::Touch(tuple(
        &tenant,
        "document",
        "target",
        "viewer",
        entity("user", "alice")?,
    )?));
    let revision = inner.write(&model, &mutations)?;
    let store = CountingStore::new(inner);
    let request = ListObjectsRequest::new(
        tenant,
        entity("user", "alice")?,
        "view",
        "document",
        10,
        None,
    )?;

    let page = Evaluator::new(&model, &store, EvaluationLimits::default())
        .list_objects(&request, revision)?;
    assert_eq!(page.objects().len(), 1);
    assert_eq!(page.objects()[0].id(), "target");
    assert_eq!(store.reverse_reads.load(Ordering::Relaxed), 1);
    Ok(())
}

#[test]
fn list_objects_indexes_nested_groups_exclusions_and_recursive_traversal()
-> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let alice = entity("user", "alice")?;
    let inner = LmdbStore::open(directory.path(), &model)?;
    let revision = inner.write(
        &model,
        &[
            Mutation::Touch(tuple(&tenant, "group", "inner", "member", alice.clone())?),
            Mutation::Touch(tuple(
                &tenant,
                "group",
                "outer",
                "member",
                EntityRef::subject_set("group", "inner", "member")?,
            )?),
            Mutation::Touch(tuple(
                &tenant,
                "folder",
                "root",
                "viewer",
                EntityRef::subject_set("group", "outer", "member")?,
            )?),
            Mutation::Touch(tuple(
                &tenant,
                "folder",
                "child",
                "parent",
                entity("folder", "root")?,
            )?),
            Mutation::Touch(tuple(
                &tenant,
                "document",
                "report",
                "parent",
                entity("folder", "child")?,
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
        ],
    )?;
    let store = CountingStore::new(inner);
    let request = ListObjectsRequest::new(tenant, alice, "view", "document", 10, None)?;

    let page = Evaluator::new(&model, &store, EvaluationLimits::default())
        .list_objects(&request, revision)?;
    assert_eq!(
        page.objects().iter().map(EntityRef::id).collect::<Vec<_>>(),
        ["report"]
    );
    assert!(store.reverse_reads.load(Ordering::Relaxed) > 1);
    Ok(())
}

#[test]
fn crash_after_commit_reopens_the_complete_revision() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let model = compile_model(MODEL)?;
    let status = Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "crash_writer_helper"])
        .env("WEAVE_LMDB_CRASH_PATH", directory.path())
        .status()?;
    assert!(!status.success());

    let store = LmdbStore::open(directory.path(), &model)?;
    assert_eq!(
        store.latest_revision()?,
        auth(&model, Revision::from_u64(1))
    );
    assert_eq!(
        decision(&store, auth(&model, Revision::from_u64(1)), "committed")?,
        Outcome::Allow
    );
    Ok(())
}

#[test]
fn kill_during_commit_recovers_atomically() -> Result<(), Box<dyn Error>> {
    const EXPECTED: usize = 25_000;
    let model = compile_model(MODEL)?;
    for attempt in 0..3 {
        let directory = TempDir::new()?;
        {
            let store = LmdbStore::open(directory.path(), &model)?;
            store.sync()?;
        }
        let ready = directory.path().join(format!("ready-{attempt}"));
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--ignored", "--exact", "kill_writer_helper"])
            .env("WEAVE_LMDB_KILL_PATH", directory.path())
            .env("WEAVE_LMDB_READY_PATH", &ready)
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        if !ready.exists() {
            let _ = child.kill();
            return Err("crash helper did not become ready".into());
        }
        thread::sleep(Duration::from_millis(2));
        child.kill()?;
        let status = child.wait()?;
        assert!(!status.success());

        let store = LmdbStore::open(directory.path(), &model)?;
        let latest = store.latest_revision()?;
        assert!(
            latest.relationships() == Revision::INITIAL
                || latest.relationships() == Revision::from_u64(1)
        );
        let snapshot = store.snapshot(latest)?;
        let relationships = snapshot.read_relationships(
            &RelationshipFilter::new(TenantId::new("acme")?),
            None,
            EXPECTED + 1,
        )?;
        let expected = if latest.relationships() == Revision::INITIAL {
            0
        } else {
            EXPECTED
        };
        assert_eq!(relationships.len(), expected);
    }
    Ok(())
}

#[test]
#[ignore = "subprocess helper for crash recovery"]
fn crash_writer_helper() -> Result<(), Box<dyn Error>> {
    let path = std::env::var_os("WEAVE_LMDB_CRASH_PATH").ok_or("missing crash path")?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let store = LmdbStore::open(path, &model)?;
    store.write(
        &model,
        &[Mutation::Touch(tuple(
            &tenant,
            "document",
            "committed",
            "viewer",
            entity("user", "alice")?,
        )?)],
    )?;
    std::process::abort();
}

#[test]
#[ignore = "subprocess helper for multi-process visibility"]
fn external_writer_helper() -> Result<(), Box<dyn Error>> {
    let path = std::env::var_os("WEAVE_LMDB_EXTERNAL_PATH").ok_or("missing external path")?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let store = LmdbStore::open(path, &model)?;
    store.write(
        &model,
        &[Mutation::Touch(tuple(
            &tenant,
            "document",
            "shared",
            "viewer",
            entity("user", "alice")?,
        )?)],
    )?;
    Ok(())
}

#[test]
#[ignore = "subprocess helper for kill-during-commit recovery"]
fn kill_writer_helper() -> Result<(), Box<dyn Error>> {
    let path = std::env::var_os("WEAVE_LMDB_KILL_PATH").ok_or("missing kill path")?;
    let ready = std::env::var_os("WEAVE_LMDB_READY_PATH").ok_or("missing ready path")?;
    let model = compile_model(MODEL)?;
    let tenant = TenantId::new("acme")?;
    let subject = entity("user", "alice")?;
    let store = LmdbStore::open(path, &model)?;
    let mutations = (0..25_000)
        .map(|index| {
            tuple(
                &tenant,
                "document",
                &format!("doc-{index:05}"),
                "viewer",
                subject.clone(),
            )
            .map(Mutation::Touch)
        })
        .collect::<Result<Vec<_>, _>>()?;
    std::fs::File::create(ready)?.sync_all()?;
    store.write(&model, &mutations)?;
    thread::sleep(Duration::from_secs(30));
    Ok(())
}

struct CountingStore {
    inner: LmdbStore,
    reverse_reads: AtomicUsize,
}

impl CountingStore {
    fn new(inner: LmdbStore) -> Self {
        Self {
            inner,
            reverse_reads: AtomicUsize::new(0),
        }
    }
}

impl RelationshipReader for CountingStore {
    fn latest_revision(&self) -> Result<AuthorizationRevision, EvaluationError> {
        self.inner.latest_revision()
    }

    fn snapshot(
        &self,
        revision: AuthorizationRevision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError> {
        Ok(Box::new(CountingSnapshot {
            inner: self.inner.snapshot(revision)?,
            reverse_reads: &self.reverse_reads,
        }))
    }
}

struct CountingSnapshot<'a> {
    inner: Box<dyn RelationshipSnapshot + 'a>,
    reverse_reads: &'a AtomicUsize,
}

impl RelationshipSnapshot for CountingSnapshot<'_> {
    fn revision(&self) -> AuthorizationRevision {
        self.inner.revision()
    }

    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        self.inner.read_relation(tenant, resource, relation, limit)
    }

    fn list_resources_by_subject(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        relations: &[Name],
        subject: &EntityRef,
        limit: usize,
    ) -> Result<Option<Vec<EntityRef>>, EvaluationError> {
        self.reverse_reads.fetch_add(1, Ordering::Relaxed);
        self.inner
            .list_resources_by_subject(tenant, resource_type, relations, subject, limit)
    }

    fn read_relationships(
        &self,
        filter: &RelationshipFilter,
        after: Option<&RelationshipTuple>,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        self.inner.read_relationships(filter, after, limit)
    }
}
