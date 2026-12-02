use std::{fs, path::Path};

use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AppState,
    installation::{database, source_objects},
    layout,
};

#[derive(Serialize, Deserialize)]
pub struct ProjectRelease {
    pub plan: String,
    pub owner: String,
    pub revision: u64,
    pub sources_revision: u64,
    pub metadata: Value,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Publication {
    version: u8,
    app: String,
    candidate: Candidate,
    draft: Option<String>,
    released: Option<String>,
    project: Option<ProjectRelease>,
    receipt: Value,
}

#[derive(PartialEq, Serialize, Deserialize)]
struct Candidate {
    settings: String,
    installed: String,
}

impl Candidate {
    fn read(root: &Path, app: &str) -> Result<Self> {
        Ok(Self {
            settings: crate::digest(&fs::read(layout::settings(root, app))?),
            installed: crate::digest(&fs::read(layout::record(root, app))?),
        })
    }
}

impl Publication {
    pub(super) fn prepare(
        root: &Path,
        app: &str,
        draft: Option<String>,
        released: Option<String>,
        project: Option<ProjectRelease>,
        receipt: Value,
    ) -> Result<Self> {
        let publication = Self {
            version: 1,
            app: app.into(),
            candidate: Candidate::read(root, app)?,
            draft,
            released,
            project,
            receipt,
        };
        if publication.draft.is_some() {
            let db = database::open(root)?;
            install(&db)?;
            db.execute(
                "INSERT INTO installation_app_publications(app_id, pending) VALUES (?1, ?2)",
                params![app, serde_json::to_string(&publication)?],
            )?;
            db.verify_read()?;
        }
        Ok(publication)
    }

    fn complete(&self, state: &AppState, confirmed: bool) -> Result<()> {
        let mut db = database::open(&state.data_root)?;
        let tx = db.transaction()?;
        if confirmed {
            if let Some(project) = &self.project {
                (state.installation.confirm_release)(&tx, &self.app, project, &self.receipt)?;
            }
            source_objects::set_reference(&tx, &self.app, "draft", self.draft.as_deref())?;
            source_objects::set_reference(&tx, &self.app, "released", self.released.as_deref())?;
        }
        if self.draft.is_some() {
            ensure!(
                tx.execute(
                    "DELETE FROM installation_app_publications WHERE app_id=?1 AND pending=?2",
                    params![self.app, serde_json::to_string(self)?],
                )? == 1,
                "The pending app publication changed before completion."
            );
        }
        tx.commit()?;
        db.verify_read()
    }

    pub(super) fn confirm(self, state: &AppState) -> Result<()> {
        self.complete(state, true)
    }
}

fn install(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_app_publications(
        app_id TEXT PRIMARY KEY NOT NULL, pending TEXT NOT NULL);",
    )?;
    Ok(())
}

pub(crate) struct RecoveredPublication {
    publication: Publication,
    confirmed: bool,
}

impl RecoveredPublication {
    pub(crate) fn read(root: &Path, cut: &Path, app: &str) -> Result<Option<Self>> {
        let db = database::open(root)?;
        if !crate::table_exists(&db, "installation_app_publications")? {
            return Ok(None);
        }
        let pending: Option<String> = db
            .query_row(
                "SELECT pending FROM installation_app_publications WHERE app_id=?1",
                [app],
                |row| row.get(0),
            )
            .optional()?;
        db.verify_read()?;
        let Some(pending) = pending else {
            return Ok(None);
        };
        let publication: Publication = serde_json::from_str(&pending)?;
        ensure!(
            publication.version == 1 && publication.app == app && publication.draft.is_some(),
            "Invalid pending publication for {app}."
        );
        let confirmed = publication.candidate == Candidate::read(cut, app)?;
        Ok(Some(Self {
            publication,
            confirmed,
        }))
    }

    pub(crate) fn complete(self, state: &AppState) -> Result<()> {
        self.publication.complete(state, self.confirmed)
    }
}

pub(crate) fn retire_without_cut(
    root: &Path,
    recovered: &std::collections::BTreeSet<String>,
) -> Result<()> {
    let mut db = database::open(root)?;
    if !crate::table_exists(&db, "installation_app_publications")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    let apps = tx
        .prepare("SELECT app_id FROM installation_app_publications")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for app in apps {
        ensure!(
            !recovered.contains(&app),
            "Recovered app {app} has an unresolved publication."
        );
        tx.execute(
            "DELETE FROM installation_app_publications WHERE app_id=?1",
            [&app],
        )?;
    }
    tx.commit()?;
    db.verify_read()
}

pub(crate) fn delete_app(db: &Connection, app: &str) -> Result<()> {
    if crate::table_exists(db, "installation_app_publications")? {
        db.execute(
            "DELETE FROM installation_app_publications WHERE app_id=?1",
            [app],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_applies_references_only_for_the_record_confirmed_by_the_app_cut() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("konae-pending-release-{}", uuid::Uuid::new_v4()));
        let restored = root.join("restored");
        let state = AppState::for_test(&root);
        let app = "pending_release";
        for path in [&root, &restored] {
            fs::create_dir_all(layout::private(path, app))?;
            fs::write(layout::settings(path, app), b"same settings")?;
        }
        fs::write(layout::record(&root, app), b"candidate record")?;
        fs::write(layout::record(&restored, app), b"previous record")?;

        let captured = "a".repeat(64);
        let record = || {
            Publication::prepare(
                &root,
                app,
                Some(captured.clone()),
                Some(captured.clone()),
                None,
                Value::Null,
            )
        };
        record()?;
        RecoveredPublication::read(&root, &restored, app)?
            .unwrap()
            .complete(&state)?;
        assert!(RecoveredPublication::read(&root, &restored, app)?.is_none());
        let db = database::open(&root)?;
        assert!(!crate::table_exists(&db, "source_versions")?);
        drop(db);

        record()?;
        fs::copy(layout::record(&root, app), layout::record(&restored, app))?;
        RecoveredPublication::read(&root, &restored, app)?
            .unwrap()
            .complete(&state)?;
        let count = database::open(&root)?.query_row(
            "SELECT count(*) FROM source_versions WHERE project=?1 AND reference=?2",
            params![app, captured],
            |row| row.get::<_, u64>(0),
        )?;
        assert_eq!(count, 2);
        assert!(RecoveredPublication::read(&root, &restored, app)?.is_none());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
