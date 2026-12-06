use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use super::{S3Settings, S3Store, not_found};

const ACTIVE: &str = ".konae/files/active-layout";

const MAX_LAYOUT_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const FILE_ID: &str = "konae-file-id";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    deployments: BTreeMap<String, Vec<Entry>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    folder: String,
    name: String,
}

#[derive(Default)]
pub(super) struct Layout {
    paths: BTreeMap<String, BTreeMap<String, String>>,
}

impl Layout {
    pub(super) async fn load(store: &S3Store, digest: &str) -> Result<Self> {
        ensure!(
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "Invalid S3 file layout digest."
        );
        let object = store
            .client
            .get_object()
            .bucket(&store.settings.bucket)
            .key(format!(
                "{}.konae/files/layouts/{digest}.json",
                store.key_prefix
            ))
            .send()
            .await
            .context("Reading the installation's S3 file layout failed.")?;
        let mut bytes = Vec::new();
        object
            .body
            .into_async_read()
            .take(MAX_LAYOUT_BYTES + 1)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() as u64 <= MAX_LAYOUT_BYTES,
            "S3 file layout is too large."
        );
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == digest,
            "S3 file layout digest differs from its configured digest."
        );
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        let doc: Document = serde_json::from_slice(bytes)?;
        ensure!(doc.version == 1, "Unsupported S3 file layout version.");
        let mut layout = Self::default();
        for (deployment, entries) in doc.deployments {
            ensure!(
                crate::app_recovery::storage::valid_app_identity(&deployment),
                "Invalid deployment in S3 file layout."
            );
            let mut used = BTreeSet::new();
            let paths = layout.paths.entry(deployment.clone()).or_default();
            for entry in entries {
                ensure!(
                    uuid::Uuid::parse_str(&entry.id).is_ok()
                        && crate::files::valid_file_id(&entry.id),
                    "Invalid file ID in S3 file layout."
                );
                ensure!(
                    !entry.folder.is_empty() && crate::files::valid_folder(&entry.folder),
                    "Invalid folder in S3 file layout."
                );
                ensure!(
                    !matches!(entry.name.as_str(), "" | "." | "..")
                        && !entry.name.contains(['/', '\\'])
                        && !entry.name.chars().any(char::is_control),
                    "Invalid file name in S3 file layout."
                );
                let path = format!("{}/{}", entry.folder, entry.name);
                ensure!(
                    deployment.len() + 1 + path.len() <= 1024,
                    "File path exceeds the S3 key limit."
                );
                ensure!(
                    used.insert(path.clone()),
                    "Two file IDs name the same S3 key."
                );
                ensure!(
                    paths.insert(entry.id, path).is_none(),
                    "Repeated file ID in S3 file layout."
                );
            }
        }
        Ok(layout)
    }

    pub(super) fn path(&self, deployment: &str, file: &str) -> Option<&str> {
        self.paths.get(deployment)?.get(file).map(String::as_str)
    }

    pub(super) fn app(&self, deployment: &str) -> Option<&BTreeMap<String, String>> {
        self.paths.get(deployment)
    }
}

impl S3Store {
    pub(in crate::file_store) fn open(settings: S3Settings) -> Self {
        let mut store = Self::new(settings);
        store.discover_layout = true;
        store
    }

    pub(super) async fn load_layout(&self) -> Result<&Layout> {
        self.layout
            .get_or_try_init(|| async {
                if self.discover_layout {
                    if let Some((digest, _)) = self.active_layout().await? {
                        return Layout::load(self, &digest).await;
                    }
                }
                Ok(Layout::default())
            })
            .await
    }

    pub(super) fn loaded_layout(&self) -> &Layout {
        static EMPTY: std::sync::LazyLock<Layout> = std::sync::LazyLock::new(Layout::default);
        self.layout.get().unwrap_or(&EMPTY)
    }

    pub(in crate::file_store) async fn candidate(
        settings: S3Settings,
        digest: &str,
    ) -> Result<Self> {
        let store = Self::new(settings);
        let layout = Layout::load(&store, digest).await?;
        store.layout.get_or_init(|| async { layout }).await;
        Ok(store)
    }

    pub(in crate::file_store) async fn active_layout(&self) -> Result<Option<(String, String)>> {
        let object = match self
            .client
            .get_object()
            .bucket(&self.settings.bucket)
            .key(format!("{}{ACTIVE}", self.key_prefix))
            .send()
            .await
        {
            Ok(object) => object,
            Err(error) if not_found(&error) => return Ok(None),
            Err(error) => {
                return Err(
                    anyhow::Error::new(error).context("Reading the active S3 file layout failed.")
                );
            }
        };
        ensure!(
            object.content_length() == Some(64),
            "Invalid active S3 file layout."
        );
        let etag = object
            .e_tag()
            .context("The active layout lacks an ETag.")?
            .to_owned();
        let mut digest = String::new();
        object
            .body
            .into_async_read()
            .take(65)
            .read_to_string(&mut digest)
            .await?;
        Ok(Some((digest, etag)))
    }

    pub(in crate::file_store) fn check_extension(&self, before: &Self, app: &str) -> Result<()> {
        for (deployment, paths) in &before.loaded_layout().paths {
            for (file, path) in paths {
                ensure!(
                    self.loaded_layout().path(deployment, file) == Some(path.as_str()),
                    "The layout changes a previously assigned S3 path."
                );
            }
        }
        for (deployment, paths) in &self.loaded_layout().paths {
            ensure!(
                deployment == app || before.loaded_layout().app(deployment) == Some(paths),
                "The layout changes another deployment."
            );
        }
        Ok(())
    }

    pub(in crate::file_store) async fn activate(
        &self,
        digest: &str,
        previous: Option<&(String, String)>,
    ) -> Result<()> {
        if previous.is_some_and(|(active, _)| active == digest) {
            return Ok(());
        }
        let request = self
            .client
            .put_object()
            .bucket(&self.settings.bucket)
            .key(format!("{}{ACTIVE}", self.key_prefix))
            .body(digest.as_bytes().to_vec().into());
        match previous {
            Some((_, etag)) => request.if_match(etag),
            None => request.if_none_match("*"),
        }
        .send()
        .await
        .context(
            "The S3 file layout could not be activated. Read the active layout before retrying.",
        )?;
        ensure!(
            self.active_layout()
                .await?
                .is_some_and(|(active, _)| active == digest),
            "S3 did not confirm the requested layout."
        );
        Ok(())
    }

    pub(in crate::file_store) fn paths_for(&self, app: &str) -> Result<&BTreeMap<String, String>> {
        self.loaded_layout()
            .app(app)
            .context("This deployment has no entries in the configured S3 file layout.")
    }

    pub(in crate::file_store) async fn original_etag(
        &self,
        app: &str,
        id: &str,
    ) -> Result<Option<String>> {
        let key = format!("{}{id}", self.deployment_prefix(app));
        match self
            .client
            .head_object()
            .bucket(&self.settings.bucket)
            .key(key)
            .send()
            .await
        {
            Ok(object) => Ok(Some(
                object
                    .e_tag()
                    .context("Original S3 object lacks an ETag.")?
                    .to_owned(),
            )),
            Err(error) if not_found(&error) => Ok(None),
            Err(error) => {
                Err(anyhow::Error::new(error).context("Checking the original S3 object failed."))
            }
        }
    }

    pub(in crate::file_store) async fn retire_original(
        &self,
        app: &str,
        id: &str,
        etag: &str,
    ) -> Result<()> {
        self.client
            .delete_object()
            .bucket(&self.settings.bucket)
            .key(format!("{}{id}", self.deployment_prefix(app)))
            .if_match(etag)
            .send()
            .await
            .context("Removing the verified original key failed.")?;
        ensure!(
            self.original_etag(app, id).await?.is_none(),
            "The original S3 key is still present."
        );
        Ok(())
    }

    pub(in crate::file_store) async fn stage_path(&self, app: &str, id: &str) -> Result<()> {
        ensure!(
            self.loaded_layout().path(app, id).is_some(),
            "File has no configured S3 path."
        );
        if self.mapped_head(app, id).await?.is_some() {
            return Ok(());
        }
        let source = self
            .client
            .get_object()
            .bucket(&self.settings.bucket)
            .key(format!("{}{id}", self.deployment_prefix(app)))
            .send()
            .await
            .context("Reading an original S3 object failed.")?;
        let length = source
            .content_length()
            .context("Original S3 object lacks a length.")?;
        ensure!(length >= 0, "Invalid S3 object length.");
        self.client
            .put_object()
            .bucket(&self.settings.bucket)
            .key(self.key(app, id))
            .if_none_match("*")
            .metadata(super::OWNER_METADATA, super::OWNER_VERSION)
            .metadata(FILE_ID, id)
            .content_length(length)
            .set_content_type(source.content_type().map(str::to_owned))
            .set_server_side_encryption(source.server_side_encryption().cloned())
            .set_ssekms_key_id(source.ssekms_key_id().map(str::to_owned))
            .body(source.body)
            .send()
            .await
            .context("Creating a private object at its configured S3 path failed.")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_store::{FileStore, blob_digest, read_all};
    use serde_json::json;

    const FIRST: &str = "00000000-0000-4000-8000-000000000001";
    const SECOND: &str = "00000000-0000-4000-8000-000000000002";

    fn entry(id: &str, folder: &str, name: &str) -> serde_json::Value {
        json!({"id":id,"folder":folder,"name":name})
    }

    fn document(rows: Vec<serde_json::Value>) -> Vec<u8> {
        serde_json::to_vec(&json!({"version":1,"deployments":{"app":rows}})).unwrap()
    }

    #[test]
    fn rejects_collisions_and_invalid_paths() {
        let good = entry(FIRST, "patient/42/log/7", "informe.pdf");
        assert!(Layout::parse(&document(vec![good.clone()])).is_ok());
        for bad in [
            entry(SECOND, "patient/42/log/7", "informe.pdf"),
            entry(FIRST, "patient/42", "other"),
            entry(SECOND, "../outside", "document"),
            entry(SECOND, "patient/42", "one/two"),
            entry(SECOND, "patient/42", ".."),
        ] {
            assert!(Layout::parse(&document(vec![good.clone(), bad])).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "uses a MinIO server with conditional writes and object metadata"]
    async fn moves_without_changing_file_id_and_rejects_an_occupied_key() -> Result<()> {
        let original = crate::file_store::tests::test_s3_store().await;
        let named = S3Store::with_prefix(original.settings.clone(), original.key_prefix.clone());
        let bytes = document(vec![
            entry(FIRST, "patient/42/log/7", "informe.pdf"),
            entry(SECOND, "patient/42", "ocupado.pdf"),
        ]);
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let client = &original.client;
        let bucket = &original.settings.bucket;
        client
            .put_object()
            .bucket(bucket)
            .key(format!(
                "{}.konae/files/layouts/{hash}.json",
                original.key_prefix
            ))
            .body(bytes.into())
            .send()
            .await?;
        let layout = Layout::load(&named, &hash).await?;
        named.layout.get_or_init(|| async { layout }).await;
        let seed = std::env::temp_dir().join(format!("file-layout-{}", uuid::Uuid::new_v4()));
        tokio::fs::write(&seed, b"example").await?;
        original.put("app", FIRST, &seed).await?;
        named.stage_path("app", FIRST).await?;
        named.stage_path("app", FIRST).await?;
        assert_eq!(read_all(&named, "app", FIRST).await?.unwrap(), b"example");
        assert_eq!(
            named.get("app", FIRST, Some(1..4)).await?.unwrap().length,
            3
        );
        assert_eq!(
            blob_digest(named.get_for_copy("app", FIRST).await?.unwrap().0)
                .await?
                .0,
            7
        );
        assert_eq!(named.objects("app").await?[0].size, 7);
        named.activate(&hash, None).await?;
        assert_eq!(named.active_layout().await?.unwrap().0, hash);
        client
            .put_object()
            .bucket(bucket)
            .key(named.key("app", SECOND))
            .body(b"belongs elsewhere".to_vec().into())
            .send()
            .await?;
        assert!(named.stage_path("app", SECOND).await.is_err());
        assert!(named.get("app", SECOND, None).await.is_err());
        assert!(named.put("app", SECOND, &seed).await.is_err());
        assert!(named.delete("app", SECOND).await.is_err());
        named.put("app", FIRST, &seed).await?;
        named.delete("app", FIRST).await?;
        assert!(named.get("app", FIRST, None).await?.is_none());
        assert!(original.get("app", FIRST, None).await?.is_none());
        tokio::fs::remove_file(seed).await?;
        Ok(())
    }
}
