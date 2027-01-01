#[tokio::test]
#[ignore]
async fn profile_direct_upload() -> anyhow::Result<()> {
    use serde_json::json;
    use std::time::Instant;

    for rows in [0, 10, 100, 1000, 10000] {
        for keep_open in [false, true] {
            let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            std::fs::create_dir(&path)?;
            let state = AppState::for_test(&path);
            let db = transfers::store(&state)?;
            db.execute(
                "WITH RECURSIVE seq(i) AS (SELECT 0 WHERE ?1>0 UNION ALL SELECT i+1 FROM seq WHERE i+1<?1)
                INSERT INTO transfers(id,principal,body,expires)
                SELECT i,'runtime:app'||(i/10)||':user-'||(i%10),'{}',?2 FROM seq",
                rusqlite::params![rows, crate::now_ms() + 600_000],
            )?;
            drop(db);
            crate::installation::database::transaction(&state, |tx| {
                let journal: String = tx.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
                let sync: i32 = tx.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
                assert_eq!((journal.as_str(), sync), ("wal", 2));
                Ok(())
            })
            .await?;
            let held = keep_open.then(|| transfers::store(&state)).transpose()?;
            let owner = "runtime:app0:new-owner";
            let receipt = json!({"ok":true});
            let mut first = 0;
            let mut admission = Vec::new();
            let mut cycles = Vec::new();
            for pass in 0..65 {
                let value = json!({"directUpload":true,"size":128});
                let start = Instant::now();
                let result = transfers::new_transfer(&state, owner, value).await?;
                let admitted = start.elapsed().as_nanos();
                let id = result["transferId"].as_str().unwrap();
                transfers::confirm_direct(&state, owner, id, &receipt).await?;
                let elapsed = start.elapsed().as_nanos();
                if pass == 0 {
                    first = elapsed;
                }
                if pass >= 5 {
                    admission.push(admitted);
                    cycles.push(elapsed);
                }
                let db = transfers::store(&state)?;
                assert_eq!(
                    db.execute(
                        "DELETE FROM file_receipts WHERE transfer_id=?1 AND principal=?2 AND body=?3",
                        [id, owner, &receipt.to_string()]
                    )?,
                    1
                );
                assert_eq!(
                    db.query_row("SELECT count(*) FROM transfers", [], |r| r.get::<_, usize>(0))?,
                    rows as usize
                );
            }
            let name = format!("upload/{rows}/{}", if keep_open { "held" } else { "closed" });
            crate::perf_samples(&name, "first_ns", &[first]);
            crate::perf_samples(&name, "admit_ns", &admission);
            crate::perf_samples(&name, "cycle_ns", &cycles);
            drop(held);
            drop(state);
            std::fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}
