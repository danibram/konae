//! Deletes layout 1 from a bucket whose installation moved to layout 2.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use konae_backup::database_log::{BucketLayout, V1_SCOPE};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{
    bucket_image::{self, MissingBuild},
    deleted_projects,
    layout_conversion::{Conversion, SourceHead, delete_objects},
    points,
};
use crate::{
    app_recovery::{StorageConfig, storage},
    file_store,
    installation::database,
    temporary::TemporaryDirectory,
};

struct Listed {
    key: String,
    etag: String,
    size: u64,
}

#[derive(Debug, Default, Eq, PartialEq, Serialize)]
struct Group {
    objects: u64,
    bytes: u64,
}

impl Group {
    fn add(&mut self, object: &Listed) {
        self.objects += 1;
        self.bytes += object.size;
    }
}

#[derive(Default)]
struct Plan {
    delete: Vec<String>,
    databases: BTreeMap<String, Group>,
    unknown: BTreeMap<String, Group>,
    uploads: Group,
    kept: BTreeMap<String, Group>,
    digest: String,
}

impl Plan {
    /// Deletes only the databases and uploads that the conversion read, and the
    /// databases of deleted apps. Every other key is kept and reported.
    fn new(mut objects: Vec<Listed>, conversion: &Conversion) -> Self {
        objects.sort_by(|left, right| left.key.cmp(&right.key));
        let mut plan = Self::default();
        let mut digest = Sha256::new();
        for object in &objects {
            let folder = object.key.split_once('/').map_or(object.key.as_str(), |(folder, _)| folder);
            let database = object.key.strip_prefix(V1_SCOPE).and_then(|rest| rest.split_once('/'));
            let group = match database {
                Some((id, _)) if conversion.databases.contains_key(id) || conversion.deleted.contains_key(id) => {
                    plan.databases.entry(id.to_owned()).or_default()
                }
                None if conversion.uploads.contains(&object.key) && !RESERVED.contains(&folder) => &mut plan.uploads,
                _ => {
                    if let Some((id, _)) = database {
                        plan.unknown.entry(id.to_owned()).or_default().add(object);
                    }
                    plan.kept.entry(folder.to_owned()).or_default().add(object);
                    continue;
                }
            };
            group.add(object);
            digest.update(json!([object.key, object.etag]).to_string());
            plan.delete.push(object.key.clone());
        }
        plan.digest = hex::encode(digest.finalize());
        plan
    }

    fn report(&self, conversion: &Conversion) -> serde_json::Value {
        let databases: Vec<_> = self.databases.iter().map(|(id, group)| {
            let converted = conversion.databases.get(id);
            let app = converted.map_or_else(|| conversion.deleted.get(id), |database| database.app.as_ref());
            json!({"id": id, "app": app, "objects": group.objects, "bytes": group.bytes, "converted": converted.is_some()})
        }).collect();
        let unknown: Vec<_> = self
            .unknown
            .iter()
            .map(|(id, group)| json!({"id": id, "objects": group.objects, "bytes": group.bytes}))
            .collect();
        let total = self.databases.values().fold(Group::default(), |sum, group| Group {
            objects: sum.objects + group.objects,
            bytes: sum.bytes + group.bytes,
        });
        let deleted: BTreeSet<_> = self
            .databases
            .keys()
            .filter(|id| !conversion.databases.contains_key(*id))
            .filter_map(|id| conversion.deleted.get(id))
            .collect();
        json!({
            "delete": {"databases": total, "uploads": self.uploads},
            "databases": databases, "deletedApps": deleted, "unknown": unknown, "kept": self.kept, "digest": self.digest,
        })
    }
}

const SCRATCH: &str = ".layout-check-";

/// Folders of a bucket that never hold a layout 1 upload to delete.
const RESERVED: [&str; 7] = ["copies", "copies-v3", "revocations", "apps", "installation", ".konae", "disk-v1"];

pub(super) async fn retire(root: &Path, confirm: Option<&str>) -> Result<()> {
    let config = StorageConfig::from_env()?.context("Set the installation storage configuration.")?;
    ensure!(!config.bootstrap, "Unset KONAE_STORAGE_BOOTSTRAP before retiring layout 1.");
    ensure!(
        storage::enrolled_layout(root)? == Some(BucketLayout::V2),
        "This volume is not on layout 2. Convert the installation and start Konae on this volume first."
    );
    storage::validate_admission(root, Some(&config))?;
    // An interrupted run leaves a full copy of the installation behind.
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(SCRATCH) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    let scratch = TemporaryDirectory(root.join(format!("{SCRATCH}{}", uuid::Uuid::new_v4())));
    crate::private_dir_builder().create(&scratch.0)?;
    let databases = bucket_image::materialize(&config, &scratch.0, MissingBuild::Skip)
        .await
        .context("Layout 2 could not be read back. Nothing was deleted.")?;
    let db = Connection::open_with_flags(database::path(&scratch.0), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let conversion = Conversion::read(&db)?
        .filter(|conversion| conversion.is_in(&config.s3))
        .context("This installation was not converted from layout 1 of this bucket. There is nothing to retire.")?;
    let read: BTreeSet<_> = databases.iter().map(|stored| stored.identity.as_str()).collect();
    let missing: Vec<_> =
        conversion.databases.keys().filter(|id| !read.contains(id.as_str())).map(String::as_str).collect();
    ensure!(missing.is_empty(), "Layout 2 does not have {}. Nothing was deleted.", missing.join(", "));
    // The conversion started from empty folders and only a Kernel on
    // layout 2 writes points, so every point is newer than the conversion.
    let published = storage::confirmed_apps_on(&db)?;
    let point = points::newest_with(&config, published.iter().map(String::as_str)).await.context(
        "Start Konae on this volume and wait for its first restore point of every app. Nothing was deleted.",
    )?;
    let heads = conversion.source_heads(&config).await?;
    let written: Vec<_> = heads.iter().filter(|(_, state)| **state == SourceHead::Changed).map(|(id, _)| *id).collect();
    ensure!(
        written.is_empty(),
        "Layout 1 received writes after the conversion, in {}. Layout 2 does not have them. Nothing was deleted.",
        written.join(", ")
    );

    let client = file_store::s3_client(&config.s3);
    let objects = konae_backup::list_s3_objects(&client, &config.s3.bucket, "")
        .await?
        .into_iter()
        .map(|object| {
            Ok(Listed {
                etag: object.e_tag().context("The bucket listed an object without an ETag.")?.to_owned(),
                size: u64::try_from(object.size().unwrap_or_default())?,
                key: object.key.context("The bucket listed an object without a key.")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let sizes: BTreeMap<_, _> = objects.iter().map(|object| (object.key.as_str(), object.size)).collect();
    let mut uploads = file_store::upload_keys(&scratch.0, &config.s3).await?;
    uploads.extend(file_store::upload_keys(&deleted_projects::volume(&scratch.0), &config.s3).await?);
    for upload in uploads {
        ensure!(
            sizes.get(upload.served.as_str()) == Some(&upload.size),
            "Layout 2 has no complete upload at {}. Nothing was deleted.",
            upload.served
        );
    }
    drop(sizes);
    let plan = Plan::new(objects, &conversion);
    let Some(confirm) = confirm else {
        let mut report = plan.report(&conversion);
        report["restorePoint"] = point.into();
        println!("{report}");
        return Ok(());
    };
    ensure!(
        confirm == plan.digest,
        "The list to delete is not the one with that digest. Run storage-migrate retire again and review it. Nothing was deleted."
    );
    let summary = json!({"deleted": plan.delete.len(), "kept": plan.kept});
    // A database without its head cannot open, so no Kernel reads one that is half deleted.
    let (heads, rest): (Vec<_>, Vec<_>) =
        plan.delete.into_iter().partition(|key| key.starts_with(V1_SCOPE) && key.ends_with("/head"));
    delete_objects(&client, &config.s3.bucket, heads).await?;
    delete_objects(&client, &config.s3.bucket, rest).await?;
    println!("{summary}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_recovery::{Store, auxiliary};

    const UPLOAD: &str = "00000000-0000-4000-8000-000000000001";

    fn listed(keys: &[&str]) -> Vec<Listed> {
        keys.iter().map(|key| Listed { key: (*key).to_owned(), etag: format!("etag of {key}"), size: 10 }).collect()
    }

    fn conversion(apps: &[&str], uploads: &[String]) -> Conversion {
        let databases: serde_json::Map<_, _> = apps
            .iter()
            .flat_map(|app| {
                Store::of_app(app).map(|store| (store.identity().unwrap(), json!({"app": app, "contents": ""})))
            })
            .chain([("installation".to_owned(), json!({"app": null, "contents": ""}))])
            .collect();
        let deleted: serde_json::Map<_, _> =
            Store::of_app("old").map(|store| (store.identity().unwrap(), json!("old"))).into_iter().collect();
        serde_json::from_value(json!({
            "endpoint": "", "bucket": "", "databases": databases, "uploads": uploads, "deleted": deleted,
        }))
        .unwrap()
    }

    #[test]
    fn retirement_deletes_only_layout_1_databases_and_converted_uploads() {
        let upload = format!("notes/{UPLOAD}");
        let named = "notes/invoices/2026/first.pdf".to_owned();
        let identity = auxiliary::identity("notes", auxiliary::Kind::Identity).unwrap();
        let old = auxiliary::identity("old", auxiliary::Kind::Usage).unwrap();
        let layout_1 = [
            "sqlite-wal/v1/installation/head".to_owned(),
            "sqlite-wal/v1/installation/sources/abc".to_owned(),
            "sqlite-wal/v1/notes/head".to_owned(),
            format!("sqlite-wal/v1/{identity}/segments/1"),
            "sqlite-wal/v1/old/head".to_owned(),
            format!("sqlite-wal/v1/{old}/head"),
        ];
        let kept = [
            "copies/points/1",
            "copies/revocations/head",
            "copies-v3/a",
            "revocations/a",
            "apps/notes/data/head",
            "installation/head",
            ".konae/files/active-layout",
            "disk-v1/all/a",
            "backup.txt",
            "notes/00000000-0000-4000-8000-000000000009",
            "stranger/00000000-0000-4000-8000-000000000001",
            "old/00000000-0000-4000-8000-000000000001",
            "sqlite-wal/v2/notes/head",
            "sqlite-wal/v1/stray",
            "sqlite-wal/v1/nobody/head",
        ];
        let mut keys: Vec<&str> =
            layout_1.iter().map(String::as_str).chain([upload.as_str(), named.as_str()]).collect();
        let conversion = conversion(&["notes"], &[upload.clone(), named.clone()]);
        let wanted: BTreeSet<_> = keys.iter().map(|key| (*key).to_owned()).collect();
        keys.extend(kept);

        let plan = Plan::new(listed(&keys), &conversion);
        assert_eq!(plan.delete.iter().cloned().collect::<BTreeSet<_>>(), wanted);
        assert_eq!(plan.kept.values().map(|group| group.objects).sum::<u64>(), kept.len() as u64);
        let report = plan.report(&conversion);
        assert_eq!(report["deletedApps"], json!(["old"]));
        assert_eq!(report["unknown"], json!([{"id": "nobody", "objects": 1, "bytes": 10}]));
        assert_eq!(
            report["delete"],
            json!({"databases": {"objects": 6, "bytes": 60}, "uploads": {"objects": 2, "bytes": 20}})
        );
        assert_eq!(report["kept"]["notes"], json!({"objects": 1, "bytes": 10}));

        keys.reverse();
        assert_eq!(Plan::new(listed(&keys), &conversion).digest, plan.digest);
        let mut changed = listed(&keys);
        changed.iter_mut().find(|object| object.key == upload).unwrap().etag = "another".into();
        assert_ne!(Plan::new(changed, &conversion).digest, plan.digest);
    }

    #[test]
    fn an_app_named_like_a_reserved_folder_never_loses_that_folder() {
        for folder in RESERVED {
            let key = format!("{folder}/{UPLOAD}");
            let plan = Plan::new(listed(&[key.as_str()]), &conversion(&[], std::slice::from_ref(&key)));
            assert!(plan.delete.is_empty(), "{folder}");
        }
    }
}
