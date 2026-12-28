use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;

use super::ManifestFile;
use crate::{
    app_recovery::{StorageConfig, storage},
    installation::source_objects,
    layout,
};

const DRAFTS: &str = ".konae/copy-v3-drafts/";
const HISTORY: &str = "/.konae/copy-v3-durable-history.json";

pub(super) fn draft_path(reference: &str) -> String {
    format!("{DRAFTS}{reference}.source")
}

pub(super) fn is_draft(path: &str) -> bool {
    path.strip_prefix(DRAFTS)
        .and_then(|name| name.strip_suffix(".source"))
        .is_some_and(crate::is_lower_sha256)
}

// A draft has no app point. Its immutable source belongs to the installation.
pub(super) fn drafts(db: &Connection) -> Result<BTreeMap<String, String>> {
    let mut drafts = BTreeMap::new();
    if crate::table_exists(db, "source_versions")? {
        let condition = if crate::table_exists(db, "installation_storage_apps")? {
            "WHERE NOT EXISTS (SELECT 1 FROM installation_storage_apps WHERE app_id=project)"
        } else {
            ""
        };
        let mut query = db.prepare(&format!(
            "SELECT project,kind,reference FROM source_versions {condition}"
        ))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let reference: String = row.get(2)?;
            ensure!(
                storage::valid_app_identity(&id)
                    && crate::is_lower_sha256(&reference)
                    && row.get::<_, String>(1)? == "draft",
                "Invalid or unenrolled publication for project {id}."
            );
            drafts.insert(id, reference);
        }
    }
    Ok(drafts)
}

pub(super) fn check_draft(id: &str, reference: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        crate::digest(bytes) == reference,
        "Source digest differs for draft {id}."
    );
    source_objects::validate_unpublished(id, bytes)
}

#[derive(Clone, Copy)]
pub(super) enum RestoreSource<'a> {
    Point(&'a StorageConfig),
    Copy(&'a StorageConfig),
}

impl<'a> RestoreSource<'a> {
    pub(super) fn storage(self) -> &'a StorageConfig {
        match self {
            Self::Point(storage) | Self::Copy(storage) => storage,
        }
    }

    pub(super) async fn restore_source(self, app: &str, reference: &str, bytes: &[u8]) -> Result<()> {
        ensure!(crate::digest(bytes) == reference, "Restored source object digest differs from its signed reference.");
        if let Self::Copy(storage) = self {
            storage.sources(app)?.put_source_object(bytes).await?;
        }
        Ok(())
    }
}

pub(super) async fn restore(
    root: &Path,
    files: &[ManifestFile],
    config: Option<RestoreSource<'_>>,
) -> Result<BTreeSet<String>> {
    let mut rebuild = BTreeSet::new();
    let mut histories = BTreeSet::new();
    let mut objects = BTreeSet::new();
    for file in files {
        if let Some(id) = file
            .path
            .strip_prefix("apps/")
            .and_then(|path| path.strip_suffix(HISTORY))
        {
            ensure!(
                storage::valid_app_identity(id),
                "Invalid durable history path."
            );
            histories.insert(id.to_owned());
        } else if is_draft(&file.path) {
            objects.insert(file.path.clone());
        }
    }
    if histories.is_empty() && objects.is_empty() {
        return Ok(rebuild);
    }
    let config = config.context(
        "Restoring durable histories requires the installation's KONAE_STORAGE configuration.",
    )?;
    let apps = storage::confirmed_apps_for_copy(root)?;
    ensure!(
        apps.iter().eq(histories.iter()),
        "Portable app histories differ from the signed installation catalog."
    );
    let drafts = {
        let db = Connection::open_with_flags(
            crate::installation::database::path(root),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        drafts(&db)?
    };
    ensure!(
        drafts
            .values()
            .map(|reference| draft_path(reference))
            .collect::<BTreeSet<_>>()
            == objects,
        "Portable drafts differ from the signed installation catalog."
    );
    for (id, reference) in &drafts {
        let bytes = fs::read(root.join(draft_path(reference)))?;
        check_draft(id, reference, &bytes)?;
        source_objects::restore_unpublished(root, id, &bytes).await?;
        config.restore_source(id, reference, &bytes).await?;
    }
    if !objects.is_empty() {
        fs::remove_dir_all(root.join(DRAFTS))?;
    }
    for app in apps {
        let refs = super::blocks::source_references_for_app(root, &app)?;
        let (draft, released) = refs
            .as_ref()
            .map(|r| (r.draft.as_str(), r.released.as_str()))
            .unwrap_or_default();
        if super::restore_portable_app_history(root, &app, config, draft, released).await? {
            rebuild.insert(app);
        }
    }
    Ok(rebuild)
}

// Only an authenticated cut can authorize a restore without executable files.
pub(super) async fn require_rebuild(
    root: &Path,
    app: &str,
    config: &StorageConfig,
    history: &konae_backup::database_log::Repository,
    reference: &konae_backup::database_log::AppCutRef,
    draft: &str,
    released: &str,
) -> Result<()> {
    let bytes = history.read_app_cut(reference).await?;
    let package: konae_backup::database_log::AppCutPackage = serde_json::from_slice(&bytes)?;
    let metadata = package.metadata;
    ensure!(
        package.version == 1
            && metadata["appId"] == app
            && metadata["buildsOmitted"] == true
            && metadata["publishedRevision"] == reference.published_revision
            && metadata["permissionsSha256"] == reference.permissions_sha256
            && !layout::server(root, app).try_exists()?,
        "App {app} has no verified build or rebuild-only cut."
    );
    let digest = crate::sources::digest_folder(&layout::sources(root, app)).await?;
    ensure!(
        metadata["sourcesDigest"] == digest,
        "Saved sources differ from the confirmed cut for {app}."
    );
    source_objects::verify_publication(config, root, app, &digest, draft, released).await?;
    crate::write_atomic(
        &layout::private(root, app).join(source_objects::REBUILD_PENDING),
        &serde_json::to_vec(&serde_json::json!({
            "version": 1, "appId": app, "publishedRevision": reference.published_revision,
            "artifactVersion": metadata["artifactVersion"]
        }))?,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_unpublished_drafts_belong_to_the_installation() -> Result<()> {
        let db = Connection::open_in_memory()?;
        source_objects::install(&db)?;
        db.execute_batch(
            "CREATE TABLE installation_storage_apps(app_id TEXT PRIMARY KEY);
            INSERT INTO installation_storage_apps VALUES ('published');
            INSERT INTO source_versions VALUES ('published','released','ignored');",
        )?;
        let reference = crate::digest(b"draft");
        db.execute(
            "INSERT INTO source_versions VALUES ('editor','draft',?1)",
            [&reference],
        )?;
        assert_eq!(
            drafts(&db)?,
            BTreeMap::from([("editor".into(), reference.clone())])
        );
        assert!(is_draft(&draft_path(&reference)));
        assert!(!is_draft(&draft_path("../other")));
        assert!(check_draft("editor", &reference, b"wrong").is_err());
        db.execute("DELETE FROM installation_storage_apps", [])?;
        assert!(drafts(&db).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn encrypted_history_never_falls_back_to_local_images() -> Result<()> {
        let file = ManifestFile {
            path: format!("apps/demo{HISTORY}"),
            sha256: String::new(),
            size: 0,
            home_copy: None,
        };
        assert!(restore(Path::new("."), &[], None).await?.is_empty());
        let error = restore(Path::new("."), &[file], None).await.unwrap_err();
        assert!(error.to_string().contains("KONAE_STORAGE"));
        Ok(())
    }
}
