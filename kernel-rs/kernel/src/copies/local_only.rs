//! Carries what an installation keeps only on its volume. The bucket never had
//! it, so a stage read from the bucket would leave it behind.
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use konae_backup::SqliteSnapshot;

use super::{bucket_image::copy_tree, deleted_projects::names};
use crate::layout;

#[derive(Default)]
pub(super) struct LocalOnly {
    pub carried: Vec<String>,
    /// Their app is not in the bucket, so the new volume has no folder for them.
    pub left_behind: Vec<String>,
}

/// Holds them until `to-s3` ends, because enrolling an app replaces its folder.
fn folder(root: &Path) -> PathBuf {
    root.join(".local-only")
}

/// Copies them from `root` into the stage. `stored` names the apps that the bucket has.
pub(super) fn carry(root: &Path, stage: &Path, stored: &BTreeSet<&str>) -> Result<LocalOnly> {
    let mut found = vec![root.join("email-intake.json"), root.join("certs")];
    found.extend(names(&root.join("deleted"))?.into_iter().map(|name| root.join("deleted").join(name)));
    let catalogued: BTreeSet<_> = crate::import::backup_catalogue(stage)?.into_iter()
        .map(|backup| (backup.app, backup.record.id)).collect();
    let mut result = LocalOnly::default();
    for app in names(&layout::apps(root))? {
        let mut of_app = Vec::new();
        if !stored.contains(app.as_str()) {
            of_app.push(layout::secrets(root, &app));
        }
        let backups = layout::backups(root, &app);
        for name in names(&backups)? {
            let Some(id) = name.strip_suffix(".json") else { continue };
            if !catalogued.contains(&(app.clone(), id.to_owned())) {
                of_app.extend([backups.join(&name), backups.join(id), backups.join(format!("{id}.sqlite"))]);
            }
        }
        if layout::folder(stage, &app).is_dir() {
            found.append(&mut of_app);
        } else {
            result.left_behind.extend(present(root, &of_app)?);
        }
    }
    result.carried = present(root, &found)?;
    for name in &result.carried {
        copy(&root.join(name), &folder(stage).join(name)).with_context(|| format!("Could not copy {name}."))?;
    }
    Ok(result)
}

fn present(root: &Path, paths: &[PathBuf]) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for path in paths {
        if path.try_exists()? {
            names.push(path.strip_prefix(root)?.to_string_lossy().into_owned());
        }
    }
    Ok(names)
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    crate::private_dir_builder().recursive(true).create(to.parent().context("A copied file has no folder.")?)?;
    if from.is_dir() {
        copy_tree(from, to)?;
    } else if from.ends_with("data/secrets.sqlite") {
        SqliteSnapshot::pin(from)?.materialize(to, || Ok(()))?;
    } else {
        fs::copy(from, to)?;
    }
    Ok(fs::set_permissions(to, fs::metadata(from)?.permissions())?)
}

/// Puts them where they were. A repeated call moves what is left.
pub(super) fn install(root: &Path) -> Result<()> {
    merge(&folder(root), root)?;
    crate::optional_file(fs::remove_dir_all(folder(root)))?;
    Ok(())
}

fn merge(from: &Path, to: &Path) -> Result<()> {
    for name in names(from)? {
        let (from, to) = (from.join(&name), to.join(&name));
        if from.is_dir() && to.is_dir() {
            merge(&from, &to)?;
        } else {
            fs::rename(from, to)?;
        }
    }
    Ok(())
}
