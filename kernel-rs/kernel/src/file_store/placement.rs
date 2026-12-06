use super::*;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) async fn command(
    root: &Path,
    installation: &crate::installation::Installation,
    args: &[String],
) -> Result<()> {
    let [mode, app] = args else {
        bail!(
            "Usage: {} files-place stage|apply|retire <deployment>",
            crate::program()
        )
    };
    ensure!(
        matches!(mode.as_str(), "stage" | "apply" | "retire")
            && crate::app_recovery::storage::valid_app_identity(app),
        "Usage: {} files-place stage|apply|retire <deployment>",
        crate::program()
    );
    let digest = env_var("KONAE_S3_FILE_LAYOUT")
        .context("Set KONAE_S3_FILE_LAYOUT to the candidate layout document's SHA-256.")?;
    let settings = configured_s3()?.context("File placement requires S3.")?;
    let flat = S3Store::new(settings.clone());
    let named = S3Store::candidate(settings.clone(), &digest).await?;
    let paths = named.paths_for(app)?;
    let _stopped = if mode == "apply" {
        Some(hold_while_stopped(root, "files-place apply")?)
    } else {
        None
    };
    let state = if mode == "apply" {
        Some(recover_files_command(root, installation).await?)
    } else {
        None
    };
    let previous = named.active_layout().await?;
    if mode == "retire" {
        ensure!(
            previous
                .as_ref()
                .is_some_and(|(active, _)| active == &digest),
            "Activate and verify this layout before retiring original keys."
        );
    }
    let original = match &previous {
        Some((active, _)) => S3Store::candidate(settings, active).await?,
        None => S3Store::new(settings),
    };
    named.check_extension(&original, app)?;
    let index: Vec<serde_json::Value> = serde_json::from_slice(
        &tokio::fs::read(crate::layout::files(root, app).join("index.json")).await?,
    )?;
    let files: BTreeMap<_, _> = index
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    let mut retired = 0;
    let mut inventory = Sha256::new();
    for id in paths.keys() {
        let row = files
            .get(id.as_str())
            .context("A file in the layout is absent from the current Files index.")?;
        if mode == "stage" {
            named.stage_path(app, id).await?;
        }
        let etag = if mode == "retire" {
            let Some(etag) = flat.original_etag(app, id).await? else {
                continue;
            };
            Some(etag)
        } else {
            None
        };
        let source_store = if etag.is_some() { &flat } else { &original };
        let source = source_store
            .get(app, id, None)
            .await?
            .context("An original S3 object is missing.")?;
        let target = named
            .get(app, id, None)
            .await?
            .context("A named S3 object is missing. Run files-place stage.")?;
        let (source, target) = tokio::try_join!(blob_digest(source), blob_digest(target))?;
        ensure!(
            source == target
                && Some(source.0) == row["size"].as_u64()
                && row["sha256"].as_str().is_none_or(|hash| hash == source.1),
            "An S3 object's size or digest differs. The Files index was not changed."
        );
        inventory.update(format!("{id}\t{}\t{}\n", source.0, source.1));
        if let Some(etag) = etag {
            flat.retire_original(app, id, &etag).await?;
            retired += 1;
        }
    }
    let changed = match state {
        Some(ref state) => {
            let count = crate::files::apply_placement_folders(state, app, paths).await?;
            named.activate(&digest, previous.as_ref()).await?;
            count
        }
        None => 0,
    };
    if mode == "retire" {
        println!("Retired {retired} verified original keys.");
    } else {
        println!(
            "Verified {} named S3 objects against the original bytes. Changed {changed} file folders.",
            paths.len()
        );
        println!("Inventory SHA-256: {:x}", inventory.finalize());
    }
    Ok(())
}
