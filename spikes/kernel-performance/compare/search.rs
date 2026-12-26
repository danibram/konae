fn measured_column(name: &str) -> ActionDefinition {
    let mut action = notes_action();
    action.extra.get_mut("search").unwrap()["columns"] = json!([name]);
    action
}

#[test]
#[ignore]
fn profile_search() -> Result<()> {
    let body = measured_column("body");
    let title = measured_column("title");
    for rows in [2, 500] {
        for alternate in [false, true] {
            let db = Connection::open_in_memory()?;
            notes(&db)?;
            db.execute("WITH RECURSIVE seq(i) AS (SELECT 3 WHERE ?1>=3 UNION ALL SELECT i+1 FROM seq WHERE i<?1)
                INSERT INTO notes SELECT i,'other','Autumn','Maple tree' FROM seq", [rows])?;
            crate::restrict_database(&db)?;
            let mut samples = Vec::new();
            for pass in 0..65 {
                let start = Instant::now();
                let alice = query_as(&db, &body, "alice", "apple");
                let bob = query_as(&db, if alternate { &title } else { &body }, "bob", "apple");
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(alice, [1]);
                if alternate {
                    assert!(bob.is_empty());
                } else {
                    assert_eq!(bob, [2]);
                }
                if pass >= 5 {
                    samples.push(elapsed);
                }
            }
            let name = format!(
                "search/{rows}/{}",
                if alternate { "alternate" } else { "same" }
            );
            crate::perf_samples(&name, "pair_ns", &samples);
        }
    }
    Ok(())
}

#[test]
#[ignore]
fn verify_search_rename() -> Result<()> {
    let db = Connection::open_in_memory()?;
    notes(&db)?;
    let body = measured_column("body");
    let title = measured_column("title");
    assert_eq!(query_as(&db, &body, "alice", "apple"), [1]);
    assert!(query_as(&db, &title, "alice", "apple").is_empty());
    db.execute_batch(
        "ALTER TABLE notes RENAME COLUMN title TO temporary_name;
        ALTER TABLE notes RENAME COLUMN body TO title;
        ALTER TABLE notes RENAME COLUMN temporary_name TO body;",
    )?;
    assert_eq!(
        db.query_row("SELECT body FROM notes WHERE id=1", [], |r| r
            .get::<_, String>(0))?,
        "Spring"
    );
    assert!(
        query_as(&db, &body, "alice", "apple").is_empty(),
        "stale body after column rename"
    );
    Ok(())
}
