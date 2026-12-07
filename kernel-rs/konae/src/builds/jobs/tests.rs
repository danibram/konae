use std::{sync::Barrier, time::Duration};

use super::*;

fn database() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    initialize(&db)?;
    Ok(db)
}

fn admission<'a>(
    owner: &'a str,
    project: &'a str,
    request_id: &'a str,
    snapshot: &'a Value,
    operation: &'a Value,
) -> Admission<'a> {
    Admission {
        owner,
        project,
        request_id,
        signature: "request-signature",
        base_revision: 7,
        candidate_digest: "candidate",
        input_digest: "inputs",
        snapshot,
        modules: &Value::Null,
        operation,
    }
}

fn enqueue(db: &Connection, owner: &str, project: &str, request_id: &str) -> Result<String> {
    let input = admission(owner, project, request_id, &Value::Null, &Value::Null);
    Ok(admit(db, &input)?["buildId"].as_str().unwrap().to_owned())
}

fn claim_required(db: &Connection) -> Result<Lease> {
    claim(db)?.context("Expected a queued build.")
}

#[test]
fn concurrent_admission_replays_after_database_reopen() -> Result<()> {
    let root = std::env::temp_dir().join(format!("konae-build-jobs-{}", Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let path = root.join("jobs.sqlite");
    let run = || -> Result<()> {
        initialize(&Connection::open(&path)?)?;
        let barrier = Barrier::new(2);
        let admit = || -> Result<String> {
            let db = Connection::open(&path)?;
            db.busy_timeout(Duration::from_secs(5))?;
            barrier.wait();
            enqueue(&db, "one", "app", "request")
        };
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(admit);
            let second = scope.spawn(admit);
            (first.join().unwrap(), second.join().unwrap())
        });
        let id = first?;
        assert_eq!(id, second?);
        let db = Connection::open(&path)?;
        assert_eq!(find_by_request(&db, "one", "app", "request")?, id);
        let replayed = replay(&db, "one", "app", "request", "request-signature")?.unwrap();
        assert_eq!(replayed["buildId"], id);
        assert_eq!(replayed["baseRevision"], 7);
        assert_eq!(replayed["cursor"], 0);
        assert!(replay(&db, "one", "app", "request", "other-signature").is_err());
        assert_eq!(
            replay(&db, "two", "app", "request", "request-signature")?,
            None
        );
        let lease = claim_required(&db)?;
        assert_eq!(lease.build_id, id);
        assert!(claim(&db)?.is_none());
        Ok(())
    };
    let result = run();
    std::fs::remove_dir_all(&root)?;
    result
}

#[test]
fn scopes_and_caps_apply_before_claiming() -> Result<()> {
    let db = database()?;
    let first = enqueue(&db, "one", "app", "a")?;
    enqueue(&db, "one", "app", "b")?;
    assert!(
        enqueue(&db, "one", "app", "c")
            .unwrap_err()
            .to_string()
            .contains("project")
    );
    enqueue(&db, "one", "second", "a")?;
    enqueue(&db, "one", "second", "b")?;
    assert!(
        enqueue(&db, "one", "third", "c")
            .unwrap_err()
            .to_string()
            .contains("owner")
    );

    let peer = enqueue(&db, "two", "app", "a")?;
    enqueue(&db, "two", "app", "b")?;
    enqueue(&db, "two", "second", "a")?;
    enqueue(&db, "three", "app", "a")?;
    assert!(
        enqueue(&db, "three", "app", "b")
            .unwrap_err()
            .to_string()
            .contains("installation")
    );
    assert_eq!(enqueue(&db, "one", "app", "a")?, first);

    for (owner, project) in [("two", "app"), ("one", "second")] {
        assert_eq!(
            read(&db, owner, project, &first, 0)
                .unwrap_err()
                .to_string(),
            NOT_FOUND
        );
        assert!(cancel(&db, owner, project, &first).is_err());
        assert!(snapshot(&db, owner, project, &first).is_err());
    }
    let one = claim_required(&db)?;
    let two = claim_required(&db)?;
    assert_eq!(
        (one.build_id.as_str(), two.build_id.as_str()),
        (first.as_str(), peer.as_str())
    );
    assert!(claim(&db)?.is_none());
    finish(&db, &one, "failed", "error", &json!({}))?;
    assert_eq!(claim_required(&db)?.owner, "one");
    Ok(())
}

#[test]
fn cancelled_jobs_keep_their_retention_reservation() -> Result<()> {
    let snapshot = json!({"files":{"entry.ts": "x".repeat(4 * 1024)}});
    let operation = json!({"kind":"build"});
    let input = admission("one", "app", "a", &snapshot, &operation);
    for project_limit in [(1, u64::MAX), (u64::MAX, 1100 * 1024)] {
        let db = database()?;
        let budgets = [(u64::MAX, u64::MAX), (u64::MAX, u64::MAX), project_limit];
        let first = admit_with_budget(&db, &input, budgets)?;
        let id = first["buildId"].as_str().unwrap();
        assert_eq!(cancel(&db, "one", "app", id)?["state"], "cancelled");
        let replay = admit_with_budget(&db, &input, budgets)?;
        assert_eq!(replay["buildId"], id);
        let second = admission("one", "app", "b", &snapshot, &operation);
        assert!(
            admit_with_budget(&db, &second, budgets)
                .unwrap_err()
                .to_string()
                .contains("retention")
        );
        db.execute("UPDATE build_jobs SET expires_at=0", [])?;
        assert_eq!(
            find_by_request(&db, "one", "app", "a")
                .unwrap_err()
                .to_string(),
            NOT_FOUND
        );
        assert_eq!(expire(&db)?, 1);
        assert_eq!(
            db.query_row("SELECT count(*) FROM build_job_events", [], |row| row
                .get::<_, u64>(0))?,
            0
        );
        admit_with_budget(&db, &second, budgets)?;
    }
    Ok(())
}

#[test]
fn recovery_fences_every_write_and_holds_capacity_until_cleanup() -> Result<()> {
    let db = database()?;
    let id = enqueue(&db, "one", "app", "a")?;
    let next = enqueue(&db, "one", "app", "b")?;
    let old = claim_required(&db)?;
    assert!(!renew(&db, &old)?);
    assert!(recover(&db)?.is_none());
    db.execute("UPDATE build_jobs SET lease_until=0 WHERE id=?1", [&id])?;
    assert!(append(&db, &old, &json!({"kind":"phase","phase":"web"})).is_err());

    assert!(recover_except(&db, &[&id])?.is_none());
    let recovery = recover(&db)?.unwrap();
    assert!(recovery.recovery);
    assert_eq!(recovery.generation, old.generation + 1);
    assert_eq!(recovery.build_id, id);
    assert!(renew(&db, &old).unwrap_err().is::<LeaseLost>());
    assert!(finish(&db, &old, "failed", "error", &json!({})).is_err());
    assert!(finish_verified(&db, &old, |_| panic!("Stale lease wrote artifacts")).is_err());
    assert!(claim(&db)?.is_none());
    assert_eq!(read(&db, "one", "app", &id, 0)?["state"], "running");

    finish(&db, &recovery, "failed", "worker_lost", &json!({}))?;
    let page = read(&db, "one", "app", &id, 2)?;
    assert_eq!(page["result"]["cause"], "worker_lost");
    assert_eq!(page["events"][0], page["result"]);
    assert_eq!(page["nextCursor"], 3);
    assert_eq!(claim_required(&db)?.build_id, next);
    Ok(())
}

#[test]
fn recovery_can_reap_an_expired_job_while_its_peer_cleans_up() -> Result<()> {
    let db = database()?;
    let still_active = enqueue(&db, "one", "app", "a")?;
    let abandoned = enqueue(&db, "two", "app", "a")?;
    claim_required(&db)?;
    claim_required(&db)?;
    db.execute("UPDATE build_jobs SET lease_until=0", [])?;
    let recovery = recover_except(&db, &[&still_active])?.unwrap();
    assert_eq!(recovery.build_id, abandoned);
    finish(&db, &recovery, "failed", "worker_lost", &Value::Null)?;
    assert!(recover_except(&db, &[&still_active])?.is_none());
    assert_eq!(recover(&db)?.unwrap().build_id, still_active);
    Ok(())
}

#[test]
fn verified_result_registration_commits_or_rolls_back_with_terminal() -> Result<()> {
    let db = database()?;
    db.execute("CREATE TABLE verified (ref TEXT NOT NULL)", [])?;
    let operation = json!({"kind":"build", "mode":"production"});
    let input = admission("one", "app", "a", &Value::Null, &operation);
    admit(&db, &input)?;
    let lease = claim_required(&db)?;
    let id = &lease.build_id;
    let register = |tx: &Transaction<'_>| -> Result<Value> {
        tx.execute("INSERT INTO verified VALUES (?1)", [id])?;
        Ok(json!({"buildRef": id, "artifactDigest":"verified-digest"}))
    };
    let count = || -> Result<usize> {
        Ok(db.query_row("SELECT count(*) FROM verified", [], |row| row.get(0))?)
    };
    assert!(
        finish_verified(&db, &lease, |tx| {
            register(tx)?;
            Ok(json!({}))
        })
        .is_err()
    );
    assert_eq!(count()?, 0);
    assert_eq!(read(&db, "one", "app", id, 0)?["state"], "running");
    assert!(finish(&db, &lease, "succeeded", "completed", &json!({})).is_err());

    finish_verified(&db, &lease, register)?;
    assert_eq!(count()?, 1);
    assert_eq!(cancel(&db, "one", "app", id)?["state"], "succeeded");
    let page = read(&db, "one", "app", id, 2)?;
    assert_eq!(page["result"]["buildRef"], *id);
    assert_eq!(page["events"][0], page["result"]);

    let input = admission("one", "app", "b", &Value::Null, &operation);
    admit(&db, &input)?;
    let cancelled = claim_required(&db)?;
    assert_eq!(
        cancel(&db, "one", "app", &cancelled.build_id)?["state"],
        "running"
    );
    assert!(renew(&db, &cancelled)?);
    finish_verified(&db, &cancelled, |_| panic!("Cancelled job wrote artifacts"))?;
    let page = read(&db, "one", "app", &cancelled.build_id, 0)?;
    assert_eq!(page["result"]["status"], "cancelled");
    assert!(page["result"].get("buildRef").is_none());
    assert_eq!(count()?, 1);
    Ok(())
}

#[test]
fn pages_resume_after_rotation_and_report_terminal_early() -> Result<()> {
    let db = database()?;
    let id = enqueue(&db, "one", "app", "request")?;
    let lease = claim_required(&db)?;
    append(
        &db,
        &lease,
        &json!({
            "kind":"diagnostic","phase":"web","severity":"error","code":"E","message":"fixture"
        }),
    )?;
    let chunk = "a".repeat(8 * 1024);
    for seq in 0..145 {
        let stream = if seq % 2 == 0 { "stdout" } else { "stderr" };
        append(
            &db,
            &lease,
            &json!({"kind":"output","stream":stream,"text":chunk}),
        )?;
    }
    finish(&db, &lease, "failed", "error", &json!({"exitCode":1}))?;

    let mut after = 0;
    let mut seen = 0;
    loop {
        let page = read(&db, "one", "app", &id, after)?;
        assert_eq!(page, read(&db, "one", "app", &id, after)?);
        assert!(serde_json::to_vec(&page)?.len() <= 64 * 1024);
        let first_seq = page["firstSeq"].as_u64().unwrap();
        let events = page["events"].as_array().unwrap();
        assert!(serde_json::to_vec(events)?.len() <= 64 * 1024);
        assert!(events.len() <= 128);
        assert_eq!(page["result"]["diagnostics"][0]["message"], "fixture");
        assert_eq!(page["result"]["status"], "failed");
        if after == 0 {
            assert!(first_seq > 3);
            assert_eq!(page["truncated"], true);
            assert_eq!(page["lost"], json!({"from":1,"to":first_seq-1}));
            assert_eq!(events[0]["seq"], first_seq);
            assert!(
                page["nextCursor"].as_u64().unwrap() < page["result"]["lastSeq"].as_u64().unwrap()
            );
        } else {
            assert_eq!(page["truncated"], false);
            assert_eq!(events[0]["seq"], after + 1);
        }
        seen += events
            .iter()
            .filter(|event| event["kind"] == "result")
            .count();
        after = page["nextCursor"].as_u64().unwrap();
        if page["nextCursor"] == page["result"]["lastSeq"] {
            break;
        }
    }
    assert_eq!(seen, 1);
    let empty = read(&db, "one", "app", &id, after)?;
    assert_eq!(empty["events"], json!([]));
    assert_eq!(empty["nextCursor"], after);
    Ok(())
}

#[test]
fn escaped_output_fits_alongside_a_large_inline_result() -> Result<()> {
    let db = database()?;
    let operation = json!({
        "kind":"dependencies", "root":"app", "profile":{"mock": "x".repeat(7 * 1024)}
    });
    let input = admission("one", "app", "request", &Value::Null, &operation);
    admit(&db, &input)?;
    let lease = claim_required(&db)?;
    let chunk = "\u{1}".repeat(8192);
    append(
        &db,
        &lease,
        &json!({"kind":"output","stream":"stdout","text":chunk}),
    )?;
    let details = json!({"dependencyDiff":{"files":{"package-lock.json":"x".repeat(15_000)}}});
    finish(&db, &lease, "succeeded", "completed", &details)?;

    let mut after = 2;
    let mut output = String::new();
    loop {
        let page = read(&db, "one", "app", &lease.build_id, after)?;
        assert!(serde_json::to_vec(&page)?.len() <= 64 * 1024);
        assert_eq!(page["result"]["dependencyDiff"], details["dependencyDiff"]);
        for event in page["events"].as_array().unwrap() {
            if event["kind"] == "output" {
                output.push_str(event["text"].as_str().unwrap());
            }
        }
        let next = page["nextCursor"].as_u64().unwrap();
        assert!(next > after);
        after = next;
        if page["nextCursor"] == page["result"]["lastSeq"] {
            break;
        }
    }
    assert_eq!(output, chunk);
    Ok(())
}

#[test]
fn event_count_caps_independently_of_event_bytes() -> Result<()> {
    let db = database()?;
    let id = enqueue(&db, "one", "app", "request")?;
    let lease = claim_required(&db)?;
    for _ in 0..130 {
        append(&db, &lease, &json!({"kind":"phase","phase":"web"}))?;
    }
    let page = read(&db, "one", "app", &id, 0)?;
    assert_eq!(page["events"].as_array().unwrap().len(), 128);
    assert_eq!(page["nextCursor"], 128);
    assert_eq!(page["firstSeq"], 1);
    assert_eq!(page["truncated"], false);
    assert_eq!(read(&db, "one", "app", &id, 128)?["nextCursor"], 132);
    Ok(())
}

#[test]
fn dependency_results_keep_the_original_diff_bytes() -> Result<()> {
    let db = database()?;
    let snapshot = json!({"files":{"index.html":"old"}});
    let operation =
        json!({"kind":"dependencies","root":"app/build","profile":{"mode":"dependencies"}});
    for (request, length) in [("inline", 64), ("transfer", 100_000)] {
        let input = admission("one", "app", request, &snapshot, &operation);
        assert_eq!(admit(&db, &input)?["dependencyRoot"], "app/build");
        let lease = claim_required(&db)?;
        assert_eq!(lease.operation, operation);
        let diff = json!({"files":{"build/package-lock.json": "x".repeat(length)}});
        finish(
            &db,
            &lease,
            "succeeded",
            "completed",
            &json!({"dependencyDiff":diff}),
        )?;
        let id = &lease.build_id;
        let page = read(&db, "one", "app", id, 2)?;
        assert_eq!(page["result"]["status"], "succeeded");
        let bytes = dependency_diff(&db, "one", "app", id)?;
        assert_eq!(serde_json::from_slice::<Value>(&bytes)?, diff);
        assert_eq!(snapshot, lease.snapshot);
        assert_eq!(super::snapshot(&db, "one", "app", id)?, snapshot);
        assert!(dependency_diff(&db, "two", "app", id).is_err());
        if request == "transfer" {
            assert_eq!(page["result"]["dependencyDiffDigest"], digest(&bytes));
            assert!(page["result"]["dependencyDiff"].is_null());
        } else {
            assert_eq!(page["result"]["dependencyDiff"], diff);
        }
        assert_eq!(page["result"], page["events"][0]);
    }
    Ok(())
}

#[test]
fn project_deletion_hides_running_jobs_until_the_worker_reaps_them() -> Result<()> {
    let db = database()?;
    let running = enqueue(&db, "one", "app", "a")?;
    enqueue(&db, "one", "app", "b")?;
    let peer = enqueue(&db, "one", "second", "a")?;
    let lease = claim_required(&db)?;
    let tx = write(&db)?;
    forget_project(&tx, "one", "app")?;
    tx.commit()?;
    assert!(find_by_request(&db, "one", "app", "b").is_err());
    assert!(read(&db, "one", "app", &running, 0).is_err());
    assert!(renew(&db, &lease)?);
    assert!(claim(&db)?.is_none());
    finish(&db, &lease, "cancelled", "cancelled", &json!({}))?;
    assert_eq!(claim_required(&db)?.build_id, peer);
    Ok(())
}
