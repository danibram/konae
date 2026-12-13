use super::*;
use std::fs;

const RECEIPT: &str = "local-sqlite-cache-v1";

#[derive(Serialize, Deserialize)]
struct Receipt {
    head: Head,
    #[serde(default)]
    generation: Option<[u8; 16]>,
    bytes: u64,
    sha256: String,
}

/// Only a writer that finished closing successfully can supply this candidate.
/// The owner must keep the database exclusively locked until staging completes.
pub struct ClosedImage {
    path: PathBuf,
    installation: bool,
    pub(super) head: Head,
    scope: String,
    key: Arc<CopyKey>,
}

fn regular(path: &Path) -> Result<u64> {
    let metadata = path.symlink_metadata()?;
    ensure!(metadata.is_file(), "Expected a regular SQLite cache file.");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(metadata.nlink() == 1, "SQLite cache file has aliases.");
    }
    Ok(metadata.len())
}

impl ClosedImage {
    /// Move the closed database into an empty private staging directory.
    /// No cache writes or other local changes are needed for S3 durability.
    pub fn stage(self, directory: &Path) -> Result<()> {
        self.stage_image(directory, None, false)
    }

    /// Keep konae.sqlite at its usual path for stopped installation commands.
    pub fn stage_for_restart(self, directory: &Path, generation: [u8; 16]) -> Result<()> {
        let copy = self.installation;
        self.stage_image(directory, Some(generation), copy)
    }

    fn stage_image(self, directory: &Path, generation: Option<[u8; 16]>, copy: bool) -> Result<()> {
        regular(&self.path)?;
        let sidecar_bytes = |suffix| -> Result<u64> {
            let path = crate::sqlite_files::with_suffix(&self.path, suffix);
            match path.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
                _ => regular(&path),
            }
        };
        ensure!(sidecar_bytes("-journal")? == 0, "SQLite still has a journal.");
        let pinned = sidecar_bytes("-wal")? > 0;
        let image = directory.join("image.sqlite");
        ensure!(
            !image.try_exists()?,
            "SQLite cache staging directory is occupied."
        );
        let (bytes, sha256) = if pinned {
            // A reader can outlive the writer. Let SQLite read the latest committed
            // pages into a separate file without moving the reader's database.
            ensure!(generation.is_some(), "SQLite still has a journal.");
            sidecar_bytes("-shm")?;
            let snapshot = crate::SqliteSnapshot::pin(&self.path)?;
            ensure!(snapshot.wal, "Expected a WAL database.");
            snapshot.materialize(&image, || Ok(()))?;
            crate::checksum_file(&image)?
        } else if copy {
            crate::copy_file_with_checksum(&self.path, &image)?
        } else {
            crate::checksum_file(&self.path)?
        };
        let receipt = Receipt {
            head: self.head,
            generation,
            bytes,
            sha256,
        };
        let sealed = self
            .key
            .seal(&self.scope, RECEIPT, serde_json::to_vec(&receipt)?)?;
        fs::File::create_new(directory.join("receipt"))?.write_all(&sealed)?;
        if !copy && !pinned {
            fs::rename(&self.path, image)?;
            for path in crate::sqlite_files::sidecars(&self.path) {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }
}

fn verify(directory: &Path, key: &CopyKey, scope: &str, head: &Head) -> Result<Receipt> {
    let receipt = directory.join("receipt");
    ensure!(
        regular(&receipt)? <= (HEAD_BYTES * 2) as u64,
        "Oversized cache receipt."
    );
    let plain = key
        .open(scope, RECEIPT, &fs::read(receipt)?)
        .context("Invalid cache receipt.")?;
    let old: Receipt = serde_json::from_slice(&plain)?;
    ensure!(
        old.head.snapshot == head.snapshot && old.head.sequence <= head.sequence,
        "Cache belongs to another snapshot."
    );
    let image = directory.join("image.sqlite");
    ensure!(
        regular(&image)? == old.bytes && crate::checksum_file(&image)? == (old.bytes, old.sha256.clone()),
        "SQLite cache contents differ."
    );
    Ok(old)
}

impl Repository {
    pub(in crate::database_log) fn closed_image(
        &self,
        lease: &Lease,
        path: &Path,
    ) -> Option<ClosedImage> {
        if (self.app_read_window.is_none() && !self.installation_store())
            || lease.pending().is_some()
            || !(matches!(lease.state, LeaseState::ReadOnly) || lease.is_reclaimable())
        {
            return None;
        }
        Some(ClosedImage {
            path: path.to_owned(),
            installation: self.installation_store(),
            head: lease.version.head.clone(),
            scope: format!("{}:{}", self.bucket, self.scope),
            key: self.key.clone(),
        })
    }

    /// The caller has removed this private directory from its LRU. Never
    /// admit a local image without a fresh, authenticated remote head.
    pub async fn begin_cached_recovery(
        &self,
        destination: &Path,
        directory: &Path,
    ) -> Result<Recovery> {
        ensure!(
            self.app_read_window.is_some(),
            "Only app volumes support cached recovery."
        );
        let version = self.versioned_head().await?;
        let previous = version.head.clone();
        let lease = Lease {
            scope: self.scope.clone(),
            version,
            state: LeaseState::ReadOnly,
            recovered: false,
        };
        self.recover_cached(destination, directory, lease, previous)
            .await
    }

    pub async fn begin_cached_startup(
        &self,
        destination: &Path,
        directory: &Path,
    ) -> Result<Recovery> {
        ensure!(
            self.installation_store(),
            "Cached startup requires the installation database."
        );
        let version = self.versioned_head().await?;
        let previous = version.head.clone();
        let lease = self.claim_startup_version(version).await?;
        self.recover_cached(destination, directory, lease, previous)
            .await
    }

    async fn recover_cached(
        &self,
        destination: &Path,
        directory: &Path,
        mut lease: Lease,
        previous: Head,
    ) -> Result<Recovery> {
        let parent = destination
            .parent()
            .context("Missing recovery directory.")?;
        for path in crate::sqlite_files::paths(destination) {
            ensure!(
                !path.try_exists()?,
                "Durable recovery needs an empty SQLite destination."
            );
        }
        let temporary = Temporary(parent.join(format!(".sqlite-cache-{}", id())));
        let candidate = {
            let key = self.key.clone();
            let scope = format!("{}:{}", self.bucket, self.scope);
            let head = lease.version.head.clone();
            let directory = directory.to_owned();
            tokio::task::spawn_blocking(move || verify(&directory, &key, &scope, &head)).await?
        };
        if let Ok(receipt) = candidate {
            let base = receipt.head;
            let replay = async {
                fs::rename(directory.join("image.sqlite"), &temporary.0)?;
                let mut image = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&temporary.0)?;
                self.apply_history(&mut lease, parent, &mut image, Some(&base))
                    .await?;
                image.sync_all()?;
                drop(image);
                validate_image(&temporary.0)
            }
            .await;
            if replay.is_ok() {
                if lease.is_read_only() {
                    self.verify_lease(&mut lease).await?;
                } else {
                    self.renew_if_due(&mut lease).await?;
                    self.require_writer(&lease)?;
                }
                fs::hard_link(&temporary.0, destination)?;
                fs::File::open(parent)?.sync_all()?;
                lease.recovered = true;
                let mut recovered = self.recovered_image(lease, destination).await?;
                if base == previous && base.until_ms == 0 {
                    recovered.resumed_generation = receipt.generation;
                }
                recovered.cached_cut =
                    base.app_cut.is_some() && base.app_cut.as_ref() == recovered.app_cut_ref();
                return Ok(recovered);
            }
        }
        // Never patch an active database. A bad receipt, different snapshot,
        // divergent lineage or incomplete replay discards only the candidate.
        drop(temporary);
        self.recover_lease(lease, destination).await
    }
}
