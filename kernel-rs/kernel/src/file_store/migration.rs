use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{
    FileStore, LocalFolder, S3Settings, S3Store, blob_digest, describe, indexed_files,
    legacy_marker_matches, read_marker, root_marker_matches, save_blob, write_marker,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Migrated {
    pub deployments: usize,
    pub files: usize,
    pub bytes: u64,
}

/// Copies every indexed file from `source` to `target`, reads each back from
/// `target` and compares its SHA-256 with the source's, records `target` in
/// `files-store.json`, and only then removes the files from `source`. Any
/// mismatch or missing file stops it before the record changes.
pub async fn migrate(
    data_root: &Path,
    source: &dyn FileStore,
    target: &dyn FileStore,
    target_marker: &serde_json::Value,
) -> Result<Migrated> {
    migrate_files(data_root, source, target, target_marker, true).await
}

pub(crate) async fn convert_files(
    data_root: &Path,
    source: &dyn FileStore,
    settings: &S3Settings,
) -> Result<()> {
    convert_files_with_namespace(data_root, source, settings, String::new()).await
}

pub(super) async fn convert_files_with_namespace(
    data_root: &Path,
    source: &dyn FileStore,
    settings: &S3Settings,
    namespace: String,
) -> Result<()> {
    let desired = describe(Some(settings));
    let recorded = read_marker(data_root)
        .await?
        .unwrap_or_else(|| describe(None));
    if root_marker_matches(&recorded, &desired) {
        if recorded != desired {
            write_marker(data_root, &desired).await?;
        }
        return Ok(());
    }
    if legacy_marker_matches(&recorded, &desired) {
        let target = S3Store::with_prefix(settings.clone(), namespace.clone());
        let legacy = S3Store::with_prefix(settings.clone(), format!("{namespace}files/"));
        let scratch = data_root.join("transfers");
        tokio::fs::create_dir_all(&scratch).await?;
        for deployment in LocalFolder::new(data_root).deployments().await? {
            let Some(files) = indexed_files(data_root, &deployment).await? else {
                continue;
            };
            for (id, size) in files {
                let existing = target.get(&deployment, &id, None).await?;
                let old = legacy.get(&deployment, &id, None).await?;
                if let Some(blob) = existing {
                    ensure!(
                        blob.length == size,
                        "Indexed file {id} of Deployment {deployment} has {} bytes at the new S3 key, expected {size}.",
                        blob.length
                    );
                    if let Some(old) = old {
                        let (_, new_digest) = blob_digest(blob).await?;
                        let (_, old_digest) = blob_digest(old).await?;
                        ensure!(
                            new_digest == old_digest,
                            "Indexed file {id} of Deployment {deployment} differs between the old and new S3 keys."
                        );
                    } else {
                        ensure!(
                            target.owns_object(&deployment, &id).await?,
                            "Indexed file {id} of Deployment {deployment} has no ownership metadata at the new S3 key."
                        );
                        let (_, _) = blob_digest(blob).await?;
                    }
                    continue;
                }
                let blob = old
                    .with_context(|| format!("Indexed file {id} of Deployment {deployment} is missing under both S3 keys."))?;
                let temp = scratch.join(format!(".files-migrate-{}", uuid::Uuid::new_v4()));
                let copied = async {
                    let (length, digest) = save_blob(blob, &temp).await?;
                    ensure!(length == size, "Legacy file {id} of Deployment {deployment} has {length} bytes, but its index says {size}.");
                    target.put(&deployment, &id, &temp).await?;
                    let stored = target.get(&deployment, &id, None).await?.context("Migrated file is missing at the new S3 key.")?;
                    let (stored_length, stored_digest) = blob_digest(stored).await?;
                    ensure!(stored_length == length && stored_digest == digest, "Legacy file {id} of Deployment {deployment} did not verify at the new S3 key.");
                    Ok::<(), anyhow::Error>(())
                }.await;
                let _ = tokio::fs::remove_file(&temp).await;
                copied?;
            }
        }
        write_marker(data_root, &desired).await?;
        return Ok(());
    }
    let target = S3Store::with_prefix(settings.clone(), namespace);
    migrate_files(data_root, source, &target, &desired, false).await?;
    Ok(())
}

async fn migrate_files(
    data_root: &Path,
    source: &dyn FileStore,
    target: &dyn FileStore,
    target_marker: &serde_json::Value,
    remove_source: bool,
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
            let blob = source
                .get(&deployment, &id, None)
                .await?
                .with_context(|| format!("File {id} of Deployment {deployment} is in the index but not in {}. Nothing was switched.", source.kind()))?;
            let temp = scratch.join(format!(".files-migrate-{}", uuid::Uuid::new_v4()));
            let copied = async {
                let (length, sha256) = save_blob(blob, &temp).await?;
                ensure!(length == size, "File {id} of Deployment {deployment} holds {length} bytes, but its index says {size}. Nothing was switched.");
                target.put(&deployment, &id, &temp).await?;
                let stored = target.get(&deployment, &id, None).await?.with_context(|| format!("File {id} did not arrive in {}.", target.kind()))?;
                let (stored_length, stored_sha256) = blob_digest(stored).await?;
                ensure!(
                    stored_length == length && stored_sha256 == sha256,
                    "File {id} of Deployment {deployment} reads back from {} with another SHA-256. Nothing was switched.",
                    target.kind()
                );
                Ok::<_, anyhow::Error>(length)
            }
            .await;
            let _ = tokio::fs::remove_file(&temp).await;
            summary.bytes += copied?;
            summary.files += 1;
            if remove_source {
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
