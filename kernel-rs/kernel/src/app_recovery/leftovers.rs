//! What earlier processes left on the disk of an installation that stores its data
//! in S3. Recovery sets the local copy that it replaces aside, and a process that
//! stops halfway leaves its staging folder.

use anyhow::Result;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub(crate) const APP_QUARANTINE: &str = ".s3-app-quarantine";
pub(crate) const AUXILIARY_QUARANTINE: &str = ".s3-auxiliary-quarantine";
pub(crate) const INSTALLATION_QUARANTINE: &str = ".s3-installation-quarantine";
pub(crate) const APP_STAGING: &str = ".s3-app-recovery-";
pub(crate) const APP_BOOTSTRAP_STAGING: &str = ".s3-app-bootstrap-";
pub(crate) const AUXILIARY_STAGING: &str = ".s3-auxiliary-";
pub(crate) const INSTALLATION_STAGING: &str = ".s3-installation-";

/// As long as the restore points of the bucket.
const QUARANTINE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Moves the folder of an app out of the way, so it opens from the bucket. What the
/// bucket never confirmed stays in the quarantine until it expires.
pub(crate) fn set_aside_app(root: &Path, app: &str) -> Result<()> {
    let folder = crate::layout::folder(root, app);
    if folder.try_exists()? {
        let quarantine = root.join(APP_QUARANTINE);
        fs::create_dir_all(&quarantine)?;
        fs::rename(folder, quarantine.join(format!("{app}-{}", uuid::Uuid::new_v4())))?;
    }
    Ok(())
}

/// Folders that this process can remove. The caller holds the lock of the data
/// folder and has not started a recovery yet.
pub(crate) fn find(root: &Path, now: SystemTime) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let staging = name.to_str().is_some_and(|name| {
            [APP_STAGING, APP_BOOTSTRAP_STAGING, AUXILIARY_STAGING, INSTALLATION_STAGING]
                .iter()
                .filter_map(|prefix| name.strip_prefix(prefix))
                .any(|suffix| uuid::Uuid::parse_str(suffix).is_ok())
        });
        if staging && entry.file_type()?.is_dir() {
            found.push(entry.path());
        }
    }
    for quarantine in [APP_QUARANTINE, AUXILIARY_QUARANTINE, INSTALLATION_QUARANTINE] {
        let entries = match fs::read_dir(root.join(quarantine)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && now.duration_since(moved_at(&entry.metadata()?)?).is_ok_and(|age| age > QUARANTINE)
            {
                found.push(entry.path());
            }
        }
    }
    Ok(found)
}

/// Moving a folder into quarantine changes its status time and keeps its
/// modification time.
fn moved_at(metadata: &fs::Metadata) -> io::Result<SystemTime> {
    let modified = metadata.modified()?;
    #[cfg(unix)]
    {
        let changed = std::os::unix::fs::MetadataExt::ctime(metadata);
        Ok(modified.max(SystemTime::UNIX_EPOCH + Duration::from_secs(changed.max(0) as u64)))
    }
    #[cfg(not(unix))]
    Ok(modified)
}

pub(crate) fn remove(folders: Vec<PathBuf>) {
    let found = folders.len();
    let removed = folders
        .into_iter()
        .filter(|folder| match fs::remove_dir_all(folder) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("Could not remove the old recovery folder {}: {error}", folder.display());
                false
            }
        })
        .count();
    if found > 0 {
        eprintln!("Removed {removed} of {found} old recovery folders from the data folder.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_interrupted_recoveries_and_old_quarantines_are_removed() -> Result<()> {
        let root = crate::temporary::TemporaryDirectory::create(&std::env::temp_dir(), "konae-leftovers-")?;
        let staging = root.0.join(format!("{APP_STAGING}{}", uuid::Uuid::new_v4()));
        let set_aside = root.0.join(APP_QUARANTINE).join("app_one-copy");
        let kept = [
            root.0.join("apps/app_one/data"),
            root.0.join(".s3-sqlite-cache-v1"),
            root.0.join(".s3-app-recovery-notes"),
        ];
        for folder in kept.iter().chain([&staging, &set_aside]) {
            fs::create_dir_all(folder)?;
            fs::write(folder.join("database.sqlite"), b"rows")?;
        }

        let now = SystemTime::now();
        assert_eq!(find(&root.0, now)?, vec![staging.clone()]);
        let later = now + QUARANTINE + Duration::from_secs(60);
        remove(find(&root.0, later)?);

        assert!(!staging.exists() && !set_aside.exists());
        assert!(root.0.join(APP_QUARANTINE).is_dir());
        assert!(kept.iter().all(|folder| folder.join("database.sqlite").is_file()));
        Ok(())
    }
}
