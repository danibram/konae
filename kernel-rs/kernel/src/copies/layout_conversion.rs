//! Moves an installation from layout 1 of its bucket to layout 2 of the same
//! bucket. The installation head of layout 2 is the last object written, so
//! until it exists every Kernel still opens layout 1.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use aws_sdk_s3::Client;
use futures_util::FutureExt;
use konae_backup::database_log::BucketLayout;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{
    bucket_image::{self, MissingBuild},
    deleted_projects,
};
use crate::{
    app_recovery::{StorageConfig, Store},
    file_store::{self, S3Settings},
    installation::{app_catalog, configuration, database},
};

const TABLE: &str = "installation_layout_conversion";
const CLAIM: &str = "installation/conversion";
const FOLDERS: [&str; 2] = ["installation/", "apps/"];

/// What `stage-s3` read from layout 1. It travels inside the installation
/// database, so the head of layout 2 confirms it together with the data.
#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Conversion {
    endpoint: String,
    bucket: String,
    pub databases: BTreeMap<String, SourceDatabase>,
    /// The layout 1 keys of every upload that was staged.
    pub uploads: BTreeSet<String>,
    /// The layout 1 databases of apps that 0.29.1 or earlier deleted, with their
    /// app. A restore clears those tombstones, so `retire` reads them here. Later
    /// versions keep the data of a deleted project, so it is never listed here.
    pub deleted: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct SourceDatabase {
    pub app: Option<String>,
    pub contents: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SourceHead {
    Unchanged,
    Changed,
    Absent,
}

impl Conversion {
    /// Fills `stage` from layout 1 and describes what it read.
    pub async fn stage(volume: &Path, config: &StorageConfig, stage: &Path) -> Result<Self> {
        let databases = bucket_image::materialize(config, stage, MissingBuild::CopyFrom(volume)).await?;
        let mut uploads = file_store::upload_keys(stage, &config.s3).await?;
        uploads.extend(file_store::upload_keys(&deleted_projects::volume(stage), &config.s3).await?);
        let mut deleted = BTreeMap::new();
        let db = Connection::open(database::path(stage))?;
        let projects = deleted_projects::list(&db)?;
        for app in app_catalog::deleted_on(&db)?.into_iter().filter(|app| !projects.contains(app)) {
            for store in Store::of_app(&app) {
                deleted.insert(store.identity()?, app.clone());
            }
        }
        Ok(Self {
            endpoint: config.s3.endpoint.clone(),
            bucket: config.s3.bucket.clone(),
            databases: databases
                .into_iter()
                .map(|stored| {
                    let contents = stored.contents()?;
                    Ok((stored.identity, SourceDatabase { app: stored.app, contents }))
                })
                .collect::<Result<_>>()?,
            uploads: uploads.into_iter().flat_map(|upload| [upload.served, upload.original]).collect(),
            deleted,
        })
    }

    pub fn apps(&self) -> BTreeSet<&str> {
        self.databases.values().filter_map(|database| database.app.as_deref()).collect()
    }

    pub fn read(db: &Connection) -> Result<Option<Self>> {
        if !crate::exact_table_exists(db, TABLE)? {
            return Ok(None);
        }
        db.query_row(&format!("SELECT record FROM {TABLE} WHERE id=1"), [], |row| row.get::<_, String>(0))
            .optional()?
            .map(|record| serde_json::from_str(&record).context("The layout conversion record is damaged."))
            .transpose()
    }

    pub fn write(&self, db: &Connection) -> Result<()> {
        db.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {TABLE}(id INTEGER PRIMARY KEY CHECK(id=1), record TEXT NOT NULL)"
        ))?;
        db.execute(
            &format!("INSERT INTO {TABLE} VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET record=excluded.record"),
            [serde_json::to_string(self)?],
        )?;
        Ok(())
    }

    pub fn is_in(&self, s3: &S3Settings) -> bool {
        self.bucket == s3.bucket && self.endpoint == s3.endpoint
    }

    /// Compares every layout 1 database with what was staged.
    pub async fn source_heads(&self, config: &StorageConfig) -> Result<BTreeMap<&str, SourceHead>> {
        let mut source = config.clone();
        source.s3.layout = BucketLayout::V1;
        let mut heads = BTreeMap::new();
        for (identity, database) in &self.databases {
            let repository = source.repository(match &database.app {
                None => Store::Installation,
                Some(app) => Store::named(app, identity)?,
            })?;
            let state = if !repository.has_head().await? {
                SourceHead::Absent
            } else if repository.capture_confirmed_head().await?.contents()? == database.contents {
                SourceHead::Unchanged
            } else {
                SourceHead::Changed
            };
            heads.insert(identity.as_str(), state);
        }
        Ok(heads)
    }

    pub async fn check_source_unchanged(&self, config: &StorageConfig) -> Result<()> {
        let heads = self.source_heads(config).await?;
        let changed: Vec<_> =
            heads.iter().filter(|(_, state)| **state != SourceHead::Unchanged).map(|(id, _)| *id).collect();
        ensure!(
            changed.is_empty(),
            "The installation wrote to its bucket after stage-s3, in {}. Stop it and run stage-s3 again into an empty directory.",
            changed.join(", ")
        );
        Ok(())
    }
}

/// A copy made before the conversion names objects of layout 1. This makes its
/// staged installation name objects that layout 2 has.
pub(crate) async fn adopt_copy(config: &StorageConfig, current: &Path, staged: &Path) -> Result<()> {
    let read =
        |root| Conversion::read(&*database::open_with_flags(database::path(root), OpenFlags::SQLITE_OPEN_READ_ONLY)?);
    let Some(conversion) = read(current)?.filter(|conversion| conversion.is_in(&config.s3)) else { return Ok(()) };
    if read(staged)?.is_some() {
        return Ok(());
    }
    configuration::adopt(config, current, staged).await?;
    crate::import::adopt_backups(&config.repository(Store::Installation)?, current, staged).await?;
    conversion.write(&*database::open(staged)?)
}

/// The object that marks `installation/` and `apps/` as the work of one
/// unfinished `to-s3`. The next attempt may delete what that one left.
pub(super) struct Claim {
    client: Client,
    bucket: String,
    attempt: String,
}

impl Claim {
    /// `shared` is true when the bucket holds the source, which must stay.
    /// Any other bucket must be empty.
    pub async fn take(config: &StorageConfig, shared: bool) -> Result<Self> {
        let claim = Self {
            client: file_store::s3_client(&config.s3),
            bucket: config.s3.bucket.clone(),
            attempt: uuid::Uuid::new_v4().to_string(),
        };
        let mut present = BTreeSet::new();
        for prefix in if shared { &FOLDERS[..] } else { &[""] } {
            present.extend(konae_backup::list_s3_keys(&claim.client, &claim.bucket, prefix).await?);
        }
        let interrupted = present.remove(CLAIM);
        ensure!(
            present.iter().all(|key| FOLDERS.iter().any(|folder| key.starts_with(folder))),
            "Use an empty bucket. The source must stay intact."
        );
        ensure!(
            interrupted || present.is_empty(),
            "The bucket already holds objects under installation/ or apps/, and no unfinished to-s3 wrote them. Use another bucket or remove them yourself."
        );
        let previous = if interrupted { claim.read().await?.map(|(etag, _)| etag) } else { None };
        let request =
            claim.client.put_object().bucket(&claim.bucket).key(CLAIM).body(claim.attempt.clone().into_bytes().into());
        konae_backup::put_if_current(request, previous.as_deref())
            .send()
            .boxed()
            .await
            .context("The bucket could not be reserved for this conversion. Check that no other to-s3 is running.")?;
        ensure!(
            !config.repository(Store::Installation)?.has_head().await?,
            "Another to-s3 finished in this bucket. Start Konae on an empty volume to recover it."
        );
        // Listed under the claim, so this also finds what another attempt wrote until now.
        let mut left = BTreeSet::new();
        for prefix in FOLDERS {
            left.extend(konae_backup::list_s3_keys(&claim.client, &claim.bucket, prefix).await?);
        }
        left.remove(CLAIM);
        delete_objects(&claim.client, &claim.bucket, left).await?;
        Ok(claim)
    }

    async fn read(&self) -> Result<Option<(String, String)>> {
        let object = match self.client.get_object().bucket(&self.bucket).key(CLAIM).send().boxed().await {
            Ok(object) => object,
            Err(error) if konae_backup::s3_status(&error) == Some(404) => return Ok(None),
            Err(error) => return Err(anyhow::Error::new(error).context("The conversion claim could not be read.")),
        };
        let etag = object.e_tag().context("The conversion claim has no ETag.")?.to_owned();
        let attempt = String::from_utf8(object.body.collect().await?.into_bytes().to_vec())?;
        Ok(Some((etag, attempt)))
    }

    pub async fn check_held(&self) -> Result<()> {
        ensure!(
            self.read().await?.is_some_and(|(_, attempt)| attempt == self.attempt),
            "Another to-s3 took over this bucket. Let it finish."
        );
        Ok(())
    }
}

/// Removes the claim after the installation head of layout 2 exists.
pub(super) async fn release_claim(config: &StorageConfig) -> Result<()> {
    delete_objects(&file_store::s3_client(&config.s3), &config.s3.bucket, [CLAIM.to_owned()]).await
}

/// Deletes keys one by one because not every provider confirms a batch per key.
/// A key that is already gone counts as deleted.
pub(super) async fn delete_objects(
    client: &Client,
    bucket: &str,
    keys: impl IntoIterator<Item = String>,
) -> Result<()> {
    use futures_util::{StreamExt, TryStreamExt};
    futures_util::stream::iter(keys)
        .map(|key| async move {
            match client.delete_object().bucket(bucket).key(&key).send().boxed().await {
                Ok(_) => Ok(()),
                Err(error) if konae_backup::s3_status(&error) == Some(404) => Ok(()),
                Err(error) => Err(anyhow::Error::new(error).context(format!("Could not delete {key}."))),
            }
        })
        .buffer_unordered(16)
        .try_collect()
        .await
}
