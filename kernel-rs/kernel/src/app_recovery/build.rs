use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, ensure};
use konae_backup::database_log::{AppCutReuse, Repository};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AppState, Deployment, Installed, Settings, functions, installation, layout};

#[derive(Serialize, Deserialize)]
struct Manifest {
    app: String,
    files: BTreeMap<String, String>,
    #[serde(default)]
    sizes: BTreeMap<String, u64>,
    server: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Reference {
    manifest: String,
    pub(super) static_digest: String,
    pub(super) server_digest: Option<String>,
    public: Option<String>,
}

pub(crate) fn public_static(app: &Deployment) -> bool {
    !crate::is_private(app) && app.server.is_none() && !crate::modules::is_on(&app.modules, "http")
}

fn public_identity(app: &Deployment) -> Result<Option<String>> {
    if !public_static(app) {
        return Ok(None);
    }
    Ok(Some(crate::digest(&serde_json::to_vec(&(
        &app.id,
        &app.hostname,
        &app.artifact_version,
        &app.manifest,
        &app.modules,
        &app.actions,
    ))?)))
}

async fn manifest(repo: &Repository, app: &str, reference: &Reference) -> Result<Manifest> {
    let bytes = repo.read_source_object(&reference.manifest).await?;
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    ensure!(
        manifest.app == app,
        "Published assets belong to another app."
    );
    ensure!(
        !manifest.files.is_empty()
            && manifest.files.iter().all(|(path, hash)| crate::safe_relative_path(path) && crate::is_lower_sha256(hash))
            && crate::folder::version_of_digests(&manifest.files) == reference.static_digest,
        "Published manifest differs from the static artifact."
    );
    ensure!(manifest.server.is_some() == reference.server_digest.is_some(),
            "Published manifest differs from the server artifact.");
    Ok(manifest)
}

pub(crate) async fn capture(
    repo: &Repository,
    folder: &Path,
    settings: &Settings,
    installed: &Installed,
    static_digest: String,
    server_digest: Option<String>,
    previous: Option<&AppCutReuse>,
) -> Result<Reference> {
    let app = settings
        .clone()
        .deployment(installed.clone(), "https://localhost");
    let public = public_identity(&app)?;
    let old = previous
        .and_then(|cut| cut.metadata().get("publishedBuild"))
        .filter(|value| !value.is_null())
        .map(|value| serde_json::from_value::<Reference>(value.clone()))
        .transpose()?;
    if let Some(old) = &old
        && old.static_digest == static_digest
        && old.server_digest == server_digest
    {
        return Ok(Reference {
            manifest: old.manifest.clone(),
            static_digest,
            server_digest,
            public,
        });
    }
    let old = match old {
        Some(reference) => Some(manifest(repo, &app.id, &reference).await?),
        None => None,
    };
    let mut files = BTreeMap::new();
    let mut sizes = BTreeMap::new();
    let dist = crate::folder::read_dist(&folder.join("dist"))?;
    ensure!(
        crate::folder::version_of(&dist) == static_digest,
        "Published files changed during capture."
    );
    let mut added = BTreeMap::new();
    for (path, bytes) in dist {
        ensure!(
            crate::safe_relative_path(&path),
            "Invalid static artifact path."
        );
        let digest = crate::digest(&bytes);
        sizes.insert(path.clone(), bytes.len() as u64);
        if old.as_ref().and_then(|m| m.files.get(&path)) != Some(&digest) {
            added.insert(digest.clone(), bytes);
        }
        files.insert(path, digest);
    }
    repo.put_source_objects(added.into_values()).await?;
    let server = if let Some(server) = functions::read_artifact(&folder.join("server"))? {
        let bytes = serde_json::to_vec(&server)?;
        let digest = crate::digest(&bytes);
        if old.as_ref().and_then(|m| m.server.as_ref()) != Some(&digest) {
            repo.put_source_object(&bytes).await?;
        }
        Some(digest)
    } else {
        None
    };
    let bytes = serde_json::to_vec(&Manifest {
        app: app.id,
        files,
        sizes,
        server,
    })?;
    let manifest = repo.put_source_object(&bytes).await?;
    Ok(Reference {
        manifest,
        static_digest,
        server_digest,
        public,
    })
}

pub(crate) async fn materialize_static(repo: &Repository, root: &Path, app: &str, record: &str) -> Result<()> {
    let reference = serde_json::from_str(record)?;
    let build = manifest(repo, app, &reference).await?;
    let dist = layout::dist(root, app);
    ensure!(!dist.try_exists()?, "Expected an empty build destination.");
    for (name, digest) in build.files {
        let path = dist.join(name);
        let bytes = repo.read_source_object(&digest).await?;
        tokio::fs::create_dir_all(path.parent().context("Missing asset directory.")?).await?;
        tokio::fs::write(path, bytes).await?;
    }
    Ok(())
}

/// Writes a published build into a folder that has none.
pub(crate) async fn materialize(repo: &Repository, root: &Path, app: &str, record: &str) -> Result<()> {
    materialize_static(repo, root, app, record).await?;
    let build = manifest(repo, app, &serde_json::from_str(record)?).await?;
    if let Some(digest) = build.server {
        let bytes = repo.read_source_object(&digest).await?;
        functions::stage(&layout::server(root, app), Some(&serde_json::from_slice(&bytes)?)).await?;
    }
    Ok(())
}

/// The source objects that a published build needs.
pub(crate) async fn objects(repo: &Repository, app: &str, record: &str) -> Result<Vec<String>> {
    let reference: Reference = serde_json::from_str(record)?;
    let build = manifest(repo, app, &reference).await?;
    Ok(build.files.into_values().chain(build.server).chain([reference.manifest]).collect())
}

pub(crate) async fn restore(
    repo: &Repository,
    root: &Path,
    app: &str,
    value: &Value,
) -> Result<()> {
    let reference: Reference = serde_json::from_value(value.clone())?;
    let manifest = manifest(repo, app, &reference).await?;
    let folder = layout::folder(root, app);
    ensure!(
        !folder.join("dist").exists() && !folder.join("server").exists(),
        "Expected an empty build destination."
    );
    if let Some(digest) = manifest.server {
        let bytes = repo.read_source_object(&digest).await?;
        functions::stage(
            &folder.join("server"),
            Some(&serde_json::from_slice(&bytes)?),
        )
        .await?;
    }
    super::repository::verify_remote_build(root, app, &reference)?;
    tokio::fs::remove_file(
        layout::private(root, app).join(installation::source_objects::REBUILD_PENDING),
    )
    .await?;
    Ok(())
}

pub(crate) struct PublicFile {
    repo: Repository,
    record: String,
    digest: String,
    pub path: String,
    pub size: Option<u64>,
}

impl PublicFile {
    pub async fn read(&self) -> Result<Vec<u8>> {
        self.repo.read_source_object(&self.digest).await
    }

    pub async fn current(&self, state: &AppState, app: &Deployment) -> Result<bool> {
        Ok(
            installation::app_catalog::published_build(state, &app.id, &app.hostname)
                .await?
                .as_ref()
                == Some(&self.record),
        )
    }
}

async fn installed_manifest(state: &AppState, app: &Deployment) -> Result<(Repository, String, Manifest)> {
    let record = installation::app_catalog::published_build(state, &app.id, &app.hostname)
        .await?.context("No confirmed publication for this route.")?;
    let reference: Reference = serde_json::from_str(&record)?;
    let repo = super::StorageConfig::from_env()?.context("Storage unavailable.")?.repository(crate::app_recovery::Store::App(&app.id))?;
    let manifest = manifest(&repo, &app.id, &reference).await?;
    Ok((repo, record, manifest))
}

async fn check_current(state: &AppState, app: &Deployment, record: &str) -> Result<()> {
    ensure!(
        installation::app_catalog::published_build(state, &app.id, &app.hostname).await?.as_deref() == Some(record),
        "Publication changed during asset read."
    );
    Ok(())
}

pub(crate) async fn installed_asset(state: &AppState, app: &Deployment, path: &str) -> Result<Option<Vec<u8>>> {
    let _permits = state.guards.asset_permit(&app.id).await.context("Asset capacity reached.")?;
    let (repo, record, manifest) = installed_manifest(state, app).await?;
    let bytes = match manifest.files.get(path) {
        Some(digest) => Some(repo.read_source_object(digest).await?),
        None => None,
    };
    check_current(state, app, &record).await?;
    Ok(bytes)
}

pub(crate) async fn portable_build(
    state: &AppState, app: &Deployment,
) -> Result<Option<crate::temporary::TemporaryDirectory>> {
    let folder = layout::folder(&state.data_root, &app.id);
    if folder.join("dist").try_exists()? || state.files.store.kind() != "s3" {
        return Ok(None);
    }
    let (repo, record, manifest) = installed_manifest(state, app).await?;
    let reference: Reference = serde_json::from_str(&record)?;
    super::repository::verify_remote_build(&state.data_root, &app.id, &reference)?;
    let scratch = crate::temporary::TemporaryDirectory::create(&state.data_root, ".portable-build-")?;
    for (path, digest) in manifest.files {
        let target = scratch.0.join("dist").join(path);
        tokio::fs::create_dir_all(target.parent().context("Missing artifact directory.")?).await?;
        crate::write_atomic(&target, &repo.read_source_object(&digest).await?).await?;
    }
    check_current(state, app, &record).await?;
    Ok(Some(scratch))
}

pub(crate) enum InstalledDist {
    Local(std::path::PathBuf),
    Fetched(crate::temporary::TemporaryDirectory),
}

impl InstalledDist {
    pub(crate) async fn open(state: &AppState, app: &Deployment) -> Result<Self> {
        Ok(match portable_build(state, app).await? {
            Some(fetched) => Self::Fetched(fetched),
            None => Self::Local(layout::dist(&state.data_root, &app.id)),
        })
    }

    pub(crate) fn path(&self) -> std::path::PathBuf {
        match self {
            Self::Local(path) => path.clone(),
            Self::Fetched(directory) => directory.0.join("dist"),
        }
    }
}

pub(crate) async fn public_file(
    state: &AppState,
    app: &Deployment,
    candidates: Vec<String>,
) -> Result<Option<PublicFile>> {
    let Some(identity) = public_identity(app)? else {
        return Ok(None);
    };
    let Some(record) =
        installation::app_catalog::published_build(state, &app.id, &app.hostname).await?
    else {
        return Ok(None);
    };
    let reference: Reference = serde_json::from_str(&record)?;
    if reference.public.as_ref() != Some(&identity) {
        return Ok(None);
    }
    let repo = super::StorageConfig::from_env()?
        .context("Storage unavailable.")?
        .repository(crate::app_recovery::Store::App(&app.id))?;
    let manifest = manifest(&repo, &app.id, &reference).await?;
    for path in candidates {
        if let Some(digest) = manifest.files.get(&path) {
            let size = manifest.sizes.get(&path).copied();
            return Ok(Some(PublicFile {
                repo,
                record,
                digest: digest.clone(),
                path,
                size,
            }));
        }
    }
    Ok(None)
}
