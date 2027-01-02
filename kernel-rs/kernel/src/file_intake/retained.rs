use super::{accept, worker};
use crate::{AppState, Deployment, execution::WorkResource, installation::app_wakes};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) const MARKER: &str = "intakePlan";

pub(super) fn enabled(app: &Deployment) -> bool {
    crate::modules::is_on(&app.modules, "file-intake")
        && app.manifest["fileIntake"]["consumers"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| row["source"].as_str().is_some_and(|source| source.starts_with("files:")))
        })
}

struct Plan {
    digest: String,
    jobs: Vec<(accept::Consumer, String)>,
}

fn plans(app: &Deployment) -> Result<BTreeMap<String, Plan>> {
    let program: Value = serde_json::from_str(&app.actions)?;
    let mut groups = BTreeMap::new();
    for consumer in accept::declaration(app)?.consumers {
        let Some(id) = consumer.source.strip_prefix("files:") else {
            continue;
        };
        ensure!(
            app.manifest[crate::files::MANIFEST_KEY]["destinations"][id]["retain"] == true,
            "Files event requires retention."
        );
        if let Some(name) = &consumer.function {
            let server = app.server.as_ref().context("Missing Files processor.")?;
            let definitions = consumer.publish.iter().map(|name| &program["actions"][name]).collect::<Vec<_>>();
            let definition = json!([server.hashes, server.manifest.functions.get(name), definitions]);
            groups.entry(id.to_owned()).or_insert_with(Vec::new).push((consumer, definition.to_string()));
            continue;
        }
        let name = consumer.action.as_deref().context("Missing Files event action.")?;
        let definition = &program["actions"][name];
        ensure!(definition["access"] == "scheduled", "Files event requires scheduled access.");
        accept::validate_consumer_action(&consumer.id, name, &serde_json::from_value(definition.clone())?)?;
        groups.entry(id.to_owned()).or_insert_with(Vec::new).push((consumer, definition.to_string()));
    }
    groups
        .into_iter()
        .map(|(id, jobs)| {
            let digest = hex::encode(Sha256::digest(serde_json::to_vec(&jobs)?));
            Ok((id, Plan { digest, jobs }))
        })
        .collect()
}

pub(crate) struct Wake<'a>(&'a AppState, &'a str, Option<app_wakes::Reservation>);
impl Drop for Wake<'_> {
    fn drop(&mut self) {
        if self.2.is_none() {
            self.0.dispatcher.wake(WorkResource::FileIntake, self.1);
        }
    }
}

// The index persists the intent. Only the matching consumer definitions can claim it.
pub(crate) async fn prepare<'a>(
    state: &'a AppState,
    app: &'a Deployment,
    file: &mut Value,
) -> Result<Option<Wake<'a>>> {
    if !enabled(app) || file["retained"] != true {
        return Ok(None);
    }
    let Some(id) = file[crate::files::FILE_DESTINATION]["id"].as_str() else {
        return Ok(None);
    };
    let Some(plan) = plans(app)?.remove(id) else {
        return Ok(None);
    };
    file[MARKER] = json!(plan.digest);
    let reservation = app_wakes::reserve(state, WorkResource::FileIntake, &app.id).await?;
    Ok(Some(Wake(state, &app.id, reservation)))
}

fn read_index(path: &std::path::Path) -> Result<Vec<Value>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

fn unregistered<'a>(db: Option<&rusqlite::Connection>, files: &'a [Value]) -> Result<Vec<&'a Value>> {
    let mut pending: Vec<_> = files.iter().filter(|file| file.get(MARKER).is_some()).collect();
    if !pending.is_empty()
        && let Some(db) = db
        && crate::exact_table_exists(db, "__konae_intake_versions")?
    {
        let mut stmt = db.prepare("SELECT id FROM __konae_intake_versions WHERE source_id GLOB 'files:*'")?;
        let ids = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
        pending.retain(|file| !file["id"].as_str().is_some_and(|id| ids.contains(id)));
    }
    Ok(pending)
}

fn all_registered(database: Option<&std::path::Path>, files: &[Value]) -> Result<bool> {
    if !files.iter().any(|file| file.get(MARKER).is_some()) {
        return Ok(true);
    }
    let db = database.map(crate::app_db::read_optional).transpose()?.flatten();
    let ready = unregistered(db.as_deref(), files)?.is_empty();
    if let Some(db) = db {
        db.verify_read()?;
    }
    Ok(ready)
}

pub(crate) fn check_transfer(database: Option<&std::path::Path>, files: &[Value]) -> Result<()> {
    ensure!(
        all_registered(database, files)?,
        "Wait for Files to register all accepted deliveries before transferring the app."
    );
    Ok(())
}

pub(crate) fn check_kept_files(database: &std::path::Path, files: &std::path::Path) -> Result<()> {
    let index = read_index(&files.join("index.json"))?;
    ensure!(
        all_registered(Some(database), &index)?,
        "The replacement database lacks records for retained deliveries. Restore a matching database and Files index together."
    );
    Ok(())
}

pub(super) fn needs_registration(db: Option<&rusqlite::Connection>, index: &std::path::Path) -> Result<bool> {
    Ok(!unregistered(db, &read_index(index)?)?.is_empty())
}

pub(crate) fn check_release(state: &AppState, app: &Deployment, next: &Deployment) -> Result<()> {
    if !enabled(app) {
        return Ok(());
    }
    let db = crate::app_db::read_optional(&crate::layout::database(&state.data_root, &app.id))?;
    let files = read_index(&crate::layout::files(&state.data_root, &app.id).join("index.json"))?;
    let pending = unregistered(db.as_deref(), &files)?;
    if let Some(db) = db {
        check_drained(&db)?;
        db.verify_read()?;
    }
    if !pending.is_empty() {
        ensure!(
            enabled(next) && restores_definitions(&pending, &plans(app)?, &plans(next)?),
            "Wait for Files to register all accepted deliveries or restore the original consumer definitions."
        );
    }
    Ok(())
}

fn restores_definitions(pending: &[&Value], live: &BTreeMap<String, Plan>, next: &BTreeMap<String, Plan>) -> bool {
    let matches = |file: &&Value, plans: &BTreeMap<String, Plan>| {
        file[crate::files::FILE_DESTINATION]["id"]
            .as_str()
            .and_then(|id| plans.get(id))
            .is_some_and(|plan| file[MARKER] == plan.digest)
    };
    pending.iter().any(|file| !matches(file, live)) && pending.iter().all(|file| matches(file, next))
}

fn check_drained(db: &rusqlite::Connection) -> Result<()> {
    if crate::exact_table_exists(db, "__konae_intake_jobs")? {
        let busy: bool = db.query_row(
            "SELECT EXISTS(
            SELECT 1 FROM __konae_intake_jobs j JOIN __konae_intake_versions v ON v.id=j.version_id
            WHERE v.source_id GLOB 'files:*' AND j.action='' AND j.state IN ('pending','leased')
        )",
            [],
            |r| r.get(0),
        )?;
        ensure!(!busy, "Drain pending retained Intake Functions before publishing a new release.");
    }
    Ok(())
}

pub(super) async fn reconcile(state: &AppState, id: &str) -> Result<bool> {
    let Some(app) = crate::deployments::deployment_by_id(state, id).await.filter(enabled) else {
        return Ok(false);
    };
    let operation = state.copies.operations.clone().read_owned().await;
    let lock = crate::database_lock(state, id).await;
    if crate::maintenance::pause(&state.data_root, id).is_some() {
        return Ok(false);
    }
    let plans = plans(&accept::current_deployment(state, &app).await?)?;
    let path = crate::layout::files(&state.data_root, id).join("index.json");
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    worker::write_intake(state, id, (operation, lock), move |tx| {
        let files = serde_json::from_slice::<Vec<Value>>(&bytes)?;
        enqueue(tx, &plans, &files, &app.artifact_version)
    })
    .await
}

fn enqueue(
    tx: &rusqlite::Transaction<'_>,
    plans: &BTreeMap<String, Plan>,
    files: &[Value],
    release: &str,
) -> Result<bool> {
    accept::ensure_schema(tx)?;
    let mut pending: usize =
        tx.query_row("SELECT count(*) FROM __konae_intake_jobs WHERE state IN ('pending','leased')", [], |row| {
            row.get(0)
        })?;
    let mut exists = tx.prepare("SELECT EXISTS(SELECT 1 FROM __konae_intake_versions WHERE id=?1)")?;
    let mut added = false;
    for file in files.iter().rev().filter(|file| file.get(MARKER).is_some()) {
        let field = |key: &str| file[key].as_str().context("Invalid Files event metadata.");
        let version = field("id")?;
        if exists.query_row([version], |row| row.get::<_, bool>(0))? {
            continue;
        }
        let destination =
            file[crate::files::FILE_DESTINATION]["id"].as_str().context("Missing Files event destination.")?;
        let Some(plan) = plans.get(destination) else {
            continue;
        };
        ensure!(
            file["retained"] == true && file[MARKER] == plan.digest,
            "Pending Files event needs its original consumer definition."
        );
        if pending + plan.jobs.len() > accept::MAX_PENDING_JOBS_PER_APP {
            break;
        }
        let now = crate::now_ms() as i64;
        let name = field("name")?;
        let path = match file["folder"].as_str() {
            Some(folder) if !folder.is_empty() => format!("{folder}/{name}"),
            _ => name.to_owned(),
        };
        tx.execute("INSERT INTO __konae_intake_versions(id,source_id,source_version,path,sha256,size,created_at) VALUES(?1,?2,1,?3,?4,?5,?6)",
            params![version,format!("files:{destination}"),path,field("sha256")?,file["size"].as_u64().context("Invalid Files event size.")?,now])?;
        for (consumer, definition) in &plan.jobs {
            if let Some(name) = &consumer.function {
                let job = uuid::Uuid::new_v4().to_string();
                tx.execute_batch(accept::FUNCTION_JOBS_SCHEMA)?;
                tx.execute("INSERT INTO __konae_intake_jobs(id,version_id,consumer_id,action,input,action_json,state,next_attempt_at,created_at) VALUES(?1,?2,?3,'','{}','{}','pending',?4,?4)",
                    params![job,version,consumer.id,now])?;
                tx.execute(
                    "INSERT INTO __konae_intake_function_jobs(job_id,function_name,release_id) VALUES(?1,?2,?3)",
                    params![job, name, release],
                )?;
                continue;
            }
            tx.execute("INSERT INTO __konae_intake_jobs(id,version_id,consumer_id,action,input,action_json,state,next_attempt_at,created_at) VALUES(?1,?2,?3,?4,?5,?6,'pending',?7,?7)",
                params![uuid::Uuid::new_v4().to_string(),version,consumer.id,consumer.action,consumer.input.to_string(),definition,now])?;
        }
        added = true;
        pending += plan.jobs.len();
    }
    Ok(added)
}

#[test]
fn replay_indexes_once_without_a_second_blob_or_changed_consumer() {
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    let tx = db.transaction().unwrap();
    let plan = Plan {
        digest: "pinned".into(),
        jobs: vec![(
            serde_json::from_value(json!({"source":"files:nas","id":"record","action":"nas.record"})).unwrap(),
            "{}".into(),
        )],
    };
    let plans = BTreeMap::from([("nas".into(), plan)]);
    let mut files = [json!({"id":"original", "name":"one.pdf","folder":"archive/ana",
        "sha256":"digest","size":12,"retained":true,"fileDestination":{"id":"nas"},"intakePlan":"stale"})];
    assert!(enqueue(&tx, &plans, &files, "release").is_err());
    assert_eq!(unregistered(None, &files).unwrap().len(), 1);
    assert_eq!(unregistered(Some(&tx), &files).unwrap().len(), 1);
    assert!(!restores_definitions(&[&files[0]], &BTreeMap::new(), &plans));
    files[0][MARKER] = json!("pinned");
    assert!(restores_definitions(&[&files[0]], &BTreeMap::new(), &plans));
    assert!(!restores_definitions(&[&files[0]], &plans, &plans));
    assert!(enqueue(&tx, &plans, &files, "release").unwrap());
    assert!(unregistered(Some(&tx), &files).unwrap().is_empty());
    assert!(!enqueue(&tx, &plans, &files, "release").unwrap());
    let count: usize = tx.query_row("SELECT count(*) FROM __konae_intake_jobs", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);
    tx.execute("UPDATE __konae_intake_jobs SET action=''", []).unwrap();
    assert!(check_drained(&tx).is_err());
    tx.execute("UPDATE __konae_intake_jobs SET state='done'", []).unwrap();
    check_drained(&tx).unwrap();
    let versions = super::blob_references_from_view(&tx).unwrap();
    assert_eq!(versions, vec![("original".to_owned(), 12)]);
    let providers =
        BTreeMap::from([("files".to_owned(), "index".to_owned()), ("file-intake".to_owned(), "versions".to_owned())]);
    let inventory = crate::modules::blob_references_with(std::path::Path::new("."), "app", &providers, |_, _, _| {
        Ok(versions.clone())
    })
    .unwrap();
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].size, 12);
}

pub(crate) async fn owner_status(
    state: &AppState,
    app: &Deployment,
    actor: Option<&str>,
    files: &mut [Value],
) -> Result<()> {
    let Some(owner) = actor else { return Ok(()) };
    let ids: Vec<_> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file[MARKER].is_string() && file["ownerId"] == owner)
        .filter_map(|(i, file)| Some((i, file["id"].as_str()?.to_owned())))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let path = crate::layout::database(&state.data_root, &app.id);
    let statuses = tokio::task::spawn_blocking(move || -> Result<Vec<(usize, Value)>> {
        let Some(db) = crate::app_db::read_optional(&path)? else {
            return Ok(Vec::new());
        };
        let mut statuses = Vec::new();
        if crate::exact_table_exists(&db, "__konae_intake_function_jobs")? {
            let mut query = db.prepare(
                "SELECT CASE
                    WHEN max(j.state IN ('pending','leased')) THEN 'processing'
                    WHEN max(f.outcome IN ('blocked','paused','uncertain')) THEN 'blocked'
                    WHEN max(j.state='failed') THEN 'failed'
                    ELSE 'done' END, max(j.attempts)
                 FROM __konae_intake_jobs j JOIN __konae_intake_function_jobs f ON f.job_id=j.id
                 WHERE j.version_id=?1 HAVING count(*)>0",
            )?;
            for (position, id) in ids {
                use rusqlite::OptionalExtension;
                if let Some(value) = query
                    .query_row([id], |row| {
                        Ok(json!({
                            "state": row.get::<_, String>(0)?, "attempts": row.get::<_, i64>(1)?
                        }))
                    })
                    .optional()?
                {
                    statuses.push((position, value));
                }
            }
        }
        db.verified_read(statuses)
    })
    .await??;
    for (position, status) in statuses {
        files[position]["intakeStatus"] = status;
    }
    Ok(())
}
