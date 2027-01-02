use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{
    FileStore, LocalFolder, S3Settings, S3Store, blob_digest, describe, indexed_files, read_marker,
    root_marker_matches, save_blob_to, write_marker,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Migrated {
    pub deployments: usize,
    pub files: usize,
    pub bytes: u64,
}

enum SourceFiles {
    Keep,
    DeleteAfterSwitch,
}

pub async fn migrate(
    data_root: &Path,
    source: &dyn FileStore,
    target: &dyn FileStore,
    target_marker: &serde_json::Value,
) -> Result<Migrated> {
    migrate_files(data_root, source, target, target_marker, SourceFiles::DeleteAfterSwitch).await
}

pub(crate) async fn convert_files(data_root: &Path, source: &dyn FileStore, settings: &S3Settings) -> Result<()> {
    let desired = describe(Some(settings));
    let recorded = read_marker(data_root).await?.unwrap_or_else(|| describe(None));
    if root_marker_matches(&recorded, &desired) {
        if recorded != desired {
            write_marker(data_root, &desired).await?;
        }
        return Ok(());
    }
    let target = S3Store::open(settings.clone());
    migrate_files(data_root, source, &target, &desired, SourceFiles::Keep).await?;
    Ok(())
}

/// Uploads the local files, even when an interrupted attempt recorded them as
/// moved. The bucket may have lost them since.
pub(crate) async fn upload_again(data_root: &Path, settings: &S3Settings) -> Result<()> {
    crate::optional_file(std::fs::remove_file(data_root.join(super::MARKER_FILE)))?;
    convert_files(data_root, &LocalFolder::new(data_root), settings).await
}

/// Where one indexed upload is in a bucket.
pub(crate) struct UploadKey {
    pub size: u64,
    /// The key that requests read, which a placement can name.
    pub served: String,
    /// The key by file ID, which a placement may have left behind.
    pub original: String,
}

pub(crate) async fn upload_keys(data_root: &Path, settings: &S3Settings) -> Result<Vec<UploadKey>> {
    let store = S3Store::open(settings.clone());
    let mut keys = Vec::new();
    for deployment in LocalFolder::new(data_root).deployments().await? {
        for (id, size) in indexed_files(data_root, &deployment).await?.unwrap_or_default() {
            let (served, original) = store.keys_of(&deployment, &id).await?;
            keys.push(UploadKey { size, served, original });
        }
    }
    Ok(keys)
}

async fn migrate_files(
    data_root: &Path,
    source: &dyn FileStore,
    target: &dyn FileStore,
    target_marker: &serde_json::Value,
    source_files: SourceFiles,
) -> Result<Migrated> {
    let scratch = data_root.join("transfers");
    tokio::fs::create_dir_all(&scratch).await?;
    let mut summary = Migrated::default();
    let mut moved: Vec<(String, String)> = Vec::new();
    for deployment in LocalFolder::new(data_root).deployments().await? {
        let Some(files) = indexed_files(data_root, &deployment).await? else {
            ensure!(
                source.list(&deployment).await?.is_empty(),
                "Deployment {deployment} has stored files but no readable Files index. Nothing was switched."
            );
            continue;
        };
        summary.deployments += 1;
        for (id, size) in files {
            let blob = source.get(&deployment, &id, None).await?.with_context(|| {
                format!(
                    "File {id} of Deployment {deployment} is in the index but not in {}. Nothing was switched.",
                    source.kind()
                )
            })?;
            let temp = scratch.join(format!(".files-migrate-{}", uuid::Uuid::new_v4()));
            let (staged, output) = crate::temporary::TemporaryFile::create_async(temp).await?;
            let (length, sha256) = save_blob_to(blob, output).await?;
            ensure!(
                length == size,
                "File {id} of Deployment {deployment} holds {length} bytes, but its index says {size}. Nothing was switched."
            );
            target.put(&deployment, &id, staged.path()).await?;
            let stored = target
                .get(&deployment, &id, None)
                .await?
                .with_context(|| format!("File {id} did not arrive in {}.", target.kind()))?;
            let (stored_length, stored_sha256) = blob_digest(stored).await?;
            ensure!(
                stored_length == length && stored_sha256 == sha256,
                "File {id} of Deployment {deployment} reads back from {} with another SHA-256. Nothing was switched.",
                target.kind()
            );
            summary.bytes += length;
            summary.files += 1;
            if matches!(source_files, SourceFiles::DeleteAfterSwitch) {
                moved.push((deployment.clone(), id));
            }
        }
    }
    write_marker(data_root, target_marker).await?;
    for (deployment, id) in moved {
        if let Err(error) = source.delete(&deployment, &id).await {
            eprintln!(
                "konae: file {id} of Deployment {deployment} is in {} now; removing the old copy failed: {error:#}",
                target.kind()
            );
        }
    }
    Ok(summary)
}
